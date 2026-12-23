#![no_std]

//! Shared policy constants for CoralSwap contracts (issue #390).
//!
//! Single source of truth for storage TTL policy, dust guards, LP metadata
//! defaults, and router commit-reveal bounds. All four core contracts
//! (`factory`, `pair`, `router`, `lp_token`) must import from here instead of
//! defining local magic numbers.
//!
//! # Cadence math (Stellar ~5s/ledger close time)
//!
//! - 1 hour      ~= 720 ledgers
//! - 1 day       ~= 17_280 ledgers
//! - 3.5 days    ~= 60_480 ledgers (half of [`INSTANCE_TTL_EXTEND_TO`])
//! - 7 days      ~= 120_960 ledgers
//! - 30 days     ~= 518_400 ledgers
//! - 60 days     ~= 1_036_800 ledgers
//!
//! The instance-TTL policy extends when remaining TTL falls below
//! [`INSTANCE_TTL_THRESHOLD`] (3.5 days) back out to
//! [`INSTANCE_TTL_EXTEND_TO`] (7 days). Persistent LP entries live longer
//! ([`LP_PERSISTENT_THRESHOLD`] / [`LP_PERSISTENT_EXTEND_TO`]) because wallet
//! balances must survive idle periods. The factory uses its own longer bump
//! ([`FACTORY_INSTANCE_THRESHOLD`] / [`FACTORY_INSTANCE_BUMP_AMOUNT`]) since
//! it stores the pair registry.

#[cfg(test)]
extern crate std;

use ethnum::U256;
use soroban_sdk::{contractclient, xdr::ToXdr, Address, Bytes, Env, String};

// ─────────────────────────────────────────────
// LP metadata defaults & derivation (issues #392, #396)
// ─────────────────────────────────────────────

/// Default LP-token decimals. Matches SAC Stellar-asset precision (7) so
/// wallets render LP balances consistently.
pub const LP_DECIMALS: u32 = 7;

/// Fallback LP-token name when not pair-derived.
pub const LP_NAME: &str = "Coral LP";

/// Fallback LP-token symbol when not pair-derived.
pub const LP_SYMBOL: &str = "CLP";

#[contractclient(name = "TokenMetadataClient")]
#[allow(dead_code)]
trait TokenMetadataInterface {
    fn symbol(env: Env) -> String;
}

#[derive(Clone, Copy)]
struct SanitizedTokenSymbol {
    bytes: [u8; 7],
    len: usize,
}

fn token_symbol(env: &Env, token: &Address) -> Option<SanitizedTokenSymbol> {
    let symbol = TokenMetadataClient::new(env, token).try_symbol().ok()?.ok()?;
    let raw = symbol.to_bytes();
    let mut sanitized = SanitizedTokenSymbol { bytes: [0; 7], len: 0 };

    for byte in raw.iter() {
        let safe_byte = match byte {
            b'A'..=b'Z' | b'0'..=b'9' => byte,
            b'a'..=b'z' => byte - b'a' + b'A',
            _ => continue,
        };
        if sanitized.len == sanitized.bytes.len() {
            break;
        }
        sanitized.bytes[sanitized.len] = safe_byte;
        sanitized.len += 1;
    }

    (sanitized.len > 0).then_some(sanitized)
}

fn append_symbol_part(
    output: &mut [u8; 32],
    cursor: &mut usize,
    symbol: SanitizedTokenSymbol,
    max_len: usize,
) {
    let len = symbol.len.min(max_len);
    output[*cursor..*cursor + len].copy_from_slice(&symbol.bytes[..len]);
    *cursor += len;
}

fn hash_hex(hash: &[u8; 32]) -> [u8; 64] {
    const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut hex = [0; 64];
    for (index, byte) in hash.iter().enumerate() {
        hex[index * 2] = HEX_DIGITS[(byte >> 4) as usize];
        hex[index * 2 + 1] = HEX_DIGITS[(byte & 0x0F) as usize];
    }
    hex
}

/// Derives deterministic LP metadata from canonical token addresses.
///
/// If both token contracts expose a usable SEP-41 symbol, the LP name and
/// symbol include sanitized token symbols and a 64-bit hash suffix. If either
/// symbol call fails or sanitizes to empty, metadata uses a longer address hash
/// instead. All metadata stays within the 32-character SEP-41 limit.
pub fn derive_lp_metadata(env: &Env, token_a: &Address, token_b: &Address) -> (String, String) {
    let (t0, t1) = if token_a < token_b { (token_a, token_b) } else { (token_b, token_a) };

    let mut salt_data = Bytes::new(env);
    salt_data.append(&t0.clone().to_xdr(env));
    salt_data.append(&t1.clone().to_xdr(env));
    let hash: soroban_sdk::BytesN<32> = env.crypto().sha256(&salt_data).into();
    let hex = hash_hex(&hash.to_array());

    if let (Some(symbol_0), Some(symbol_1)) = (token_symbol(env, t0), token_symbol(env, t1)) {
        let mut name = [0; 32];
        let mut name_len = 0;
        name[..3].copy_from_slice(b"LP-");
        name_len += 3;
        append_symbol_part(&mut name, &mut name_len, symbol_0, 5);
        name[name_len] = b'-';
        name_len += 1;
        append_symbol_part(&mut name, &mut name_len, symbol_1, 5);
        name[name_len] = b'-';
        name_len += 1;
        name[name_len..name_len + 16].copy_from_slice(&hex[..16]);
        name_len += 16;

        let mut symbol = [0; 32];
        let mut symbol_len = 0;
        append_symbol_part(&mut symbol, &mut symbol_len, symbol_0, 7);
        symbol[symbol_len] = b'-';
        symbol_len += 1;
        append_symbol_part(&mut symbol, &mut symbol_len, symbol_1, 7);
        symbol[symbol_len] = b'-';
        symbol_len += 1;
        symbol[symbol_len..symbol_len + 16].copy_from_slice(&hex[..16]);
        symbol_len += 16;

        (String::from_bytes(env, &name[..name_len]), String::from_bytes(env, &symbol[..symbol_len]))
    } else {
        let mut name = [0; 32];
        name[..3].copy_from_slice(b"LP-");
        name[3..].copy_from_slice(&hex[..29]);
        (String::from_bytes(env, &name), String::from_bytes(env, &hex[..32]))
    }
}

// ─────────────────────────────────────────────
// Instance TTL policy (pair + router)
// ─────────────────────────────────────────────

/// Extend instance TTL when it falls below this (3.5 days).
/// Replaces legacy `TTL_THRESHOLD` magic (`60_480` in pair, `50_000` in
/// router — now unified).
pub const INSTANCE_TTL_THRESHOLD: u32 = 60_480;

/// Extend instance storage out to this many ledgers (7 days).
/// Replaces legacy `TTL_EXTEND_TO = 120_960` magic in pair/router.
pub const INSTANCE_TTL_EXTEND_TO: u32 = 120_960;

/// Extend instance TTL using the canonical pair/router policy.
pub fn extend_instance_ttl(env: &Env) {
    env.storage().instance().extend_ttl(INSTANCE_TTL_THRESHOLD, INSTANCE_TTL_EXTEND_TO);
}

// ─────────────────────────────────────────────
// Reentrancy-guard TTL (pair)
// ─────────────────────────────────────────────

/// Upper bound, in ledgers, on how long the reentrancy guard may be held.
///
/// The guard is held for the duration of one contract invocation, which lives
/// inside a single ledger. 720 ledgers (~1 hour) is deliberately far above
/// that so the TTL floor below never depends on a tight estimate.
pub const REENTRANCY_MAX_HOLD_LEDGERS: u32 = 720;

/// Threshold used when the reentrancy guard flips the lock flag.
/// Previously bare `5_000` magic in `pair::reentrancy`.
///
/// Every lock flip leaves at least this many ledgers of TTL on the entry, so a
/// held guard always outlives [`REENTRANCY_MAX_HOLD_LEDGERS`] (issue #362).
pub const REENTRANCY_TTL_THRESHOLD: u32 = 5_000;

/// Extend-to used when the reentrancy guard flips the lock flag.
pub const REENTRANCY_TTL_EXTEND_TO: u32 = 120_960;

// The guard lives in *instance* storage, i.e. in the same ledger entry as the
// rest of the pair's state, so it cannot expire independently of that state;
// what these checks protect is the guarantee that a lock flip always leaves the
// shared entry alive for longer than any operation can hold the lock.
const _: () = assert!(REENTRANCY_TTL_THRESHOLD >= REENTRANCY_MAX_HOLD_LEDGERS);
const _: () = assert!(REENTRANCY_TTL_EXTEND_TO >= REENTRANCY_TTL_THRESHOLD);
// A lock flip must never *lower* the policy the rest of the pair maintains.
const _: () = assert!(REENTRANCY_TTL_EXTEND_TO >= INSTANCE_TTL_EXTEND_TO);

/// Extend instance TTL for reentrancy-guard lock flips.
pub fn extend_reentrancy_ttl(env: &Env) {
    env.storage().instance().extend_ttl(REENTRANCY_TTL_THRESHOLD, REENTRANCY_TTL_EXTEND_TO);
}

// ─────────────────────────────────────────────
// Factory instance TTL
// ─────────────────────────────────────────────

/// Factory threshold: ~1 day. Previously `INSTANCE_LIFETIME_THRESHOLD`.
pub const FACTORY_INSTANCE_THRESHOLD: u32 = 17_280;

/// Factory bump amount: ~30 days. Previously `INSTANCE_BUMP_AMOUNT`.
pub const FACTORY_INSTANCE_BUMP_AMOUNT: u32 = 518_400;

/// Extend instance TTL using the factory policy.
pub fn extend_factory_instance_ttl(env: &Env) {
    env.storage().instance().extend_ttl(FACTORY_INSTANCE_THRESHOLD, FACTORY_INSTANCE_BUMP_AMOUNT);
}

// ─────────────────────────────────────────────
// LP-token persistent TTL
// ─────────────────────────────────────────────

/// LP persistent-entry threshold: ~30 days.
pub const LP_PERSISTENT_THRESHOLD: u32 = 518_400;

/// LP persistent-entry extend-to: ~60 days.
pub const LP_PERSISTENT_EXTEND_TO: u32 = 1_036_800;

// ─────────────────────────────────────────────
// Protocol version (issue #383)
// ─────────────────────────────────────────────

/// Protocol version reported by the pair's `version()` view and used as the
/// factory's initial `protocol_version`. The factory bumps its stored version
/// on every executed upgrade; the pair reports this constant so clients can
/// verify they are talking to a known pair implementation.
pub const PROTOCOL_VERSION: u32 = 1;

// ─────────────────────────────────────────────
// Minimum-reserve / dust policy (issue #393)
// ─────────────────────────────────────────────

/// Minimum reserve floor (in stroops) that must remain in the pool after
/// any `mint` / `burn` / `swap`.
///
/// Chosen to match `MINIMUM_LIQUIDITY = 1_000`: any operation that would
/// leave a reserve below this, or that moves less than this, is rejected
/// with a typed dust error. This prevents dozens of 1-stroop ops from
/// fragmenting state and increasing storage churn.
pub const MINIMUM_RESERVE: i128 = 1_000;

/// Minimum LP tokens that must be minted to the user on any mint path.
/// Mirrors `MINIMUM_LIQUIDITY` so dust deposits cannot create dust LP
/// positions.
pub const MIN_LIQUIDITY_FOR_USER: i128 = 1_000;

// ─────────────────────────────────────────────
// Router commit-reveal bounds (issue #389)
// ─────────────────────────────────────────────

/// Default cap on the number of simultaneously live commits tracked by the
/// router. Bounds instance-storage growth from distinct committers.
pub const DEFAULT_MAX_COMMITS: u32 = 32;

/// Default commit expiry in ledgers (~1.4 hours at 5s/ledger).
/// A commit older than `commit_ledger + expiry` can no longer be revealed
/// and may be overwritten/pruned.
pub const DEFAULT_COMMIT_EXPIRY_LEDGERS: u32 = 1_000;

/// Hard cap for admin-configured `max_commits` (prevents unbounded config).
pub const MAX_COMMITS_HARD_CAP: u32 = 1_000;

/// Hard cap for admin-configured commit expiry (~30 days).
pub const COMMIT_EXPIRY_HARD_CAP: u32 = 518_400;

// ─────────────────────────────────────────────
// Constant-product quote math (router + pair)
// ─────────────────────────────────────────────
//
// Single quote implementation shared by the router's path pricing and the
// pair's own swap math so the two can never drift. Callers resolve the
// effective fee (dynamic fee, per-pair override, ...) exactly once and pass
// it in as `fee_bps`; these helpers never look fees up themselves.

/// Basis-point denominator (100% = 10_000 bps).
pub const BPS_DENOMINATOR: i128 = 10_000;

/// Error cases for [`quote_output_amount`] / [`quote_input_amount`].
/// Each contract maps these onto its own `contracterror` enum.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuoteError {
    /// The requested input/output amount is `<= 0`.
    ZeroAmount,
    /// A reserve is `<= 0`, or the requested output drains the pool.
    InsufficientLiquidity,
    /// An intermediate product overflowed `i128`.
    Overflow,
    /// The quote truncated to zero (dust policy, issue #393).
    Dust,
    /// `fee_bps` is outside `0..10_000`.
    InvalidFee,
}

/// Exact-input quote: output received for `amount_in` against
/// `(reserve_in, reserve_out)` at an already-resolved `fee_bps`.
///
/// ```text
/// amount_out = (amount_in * (10_000 - fee_bps) * reserve_out)
///            / (reserve_in * 10_000 + amount_in * (10_000 - fee_bps))
/// ```
pub fn quote_output_amount(
    amount_in: i128,
    reserve_in: i128,
    reserve_out: i128,
    fee_bps: u32,
) -> Result<i128, QuoteError> {
    if amount_in <= 0 {
        return Err(QuoteError::ZeroAmount);
    }
    if reserve_in <= 0 || reserve_out <= 0 {
        return Err(QuoteError::InsufficientLiquidity);
    }
    let fee_factor = fee_factor(fee_bps)?;

    let amount_in_with_fee = amount_in.checked_mul(fee_factor).ok_or(QuoteError::Overflow)?;
    let numerator = amount_in_with_fee.checked_mul(reserve_out).ok_or(QuoteError::Overflow)?;
    let denominator = reserve_in
        .checked_mul(BPS_DENOMINATOR)
        .ok_or(QuoteError::Overflow)?
        .checked_add(amount_in_with_fee)
        .ok_or(QuoteError::Overflow)?;

    let out = numerator / denominator;
    // Dust policy (issue 393): truncated zero outputs are typed errors.
    if out <= 0 {
        return Err(QuoteError::Dust);
    }
    Ok(out)
}

/// Exact-output quote: input required to receive `amount_out` from
/// `(reserve_in, reserve_out)` at an already-resolved `fee_bps`.
/// Rounds up by one stroop so the pool is never short-changed.
///
/// ```text
/// amount_in = (reserve_in * amount_out * 10_000)
///           / ((reserve_out - amount_out) * (10_000 - fee_bps)) + 1
/// ```
pub fn quote_input_amount(
    amount_out: i128,
    reserve_in: i128,
    reserve_out: i128,
    fee_bps: u32,
) -> Result<i128, QuoteError> {
    if amount_out <= 0 {
        return Err(QuoteError::ZeroAmount);
    }
    if reserve_in <= 0 || reserve_out <= 0 || amount_out >= reserve_out {
        return Err(QuoteError::InsufficientLiquidity);
    }
    let fee_factor = fee_factor(fee_bps)?;

    // Exact ceiling in 256 bits: the input must cover the output, rounded up by
    // at most one unit only when the division leaves a remainder, and large
    // reserves must not overflow the intermediate product.
    let numerator = U256::from(reserve_in as u128)
        .checked_mul(U256::from(amount_out as u128))
        .and_then(|n| n.checked_mul(U256::from(BPS_DENOMINATOR as u128)))
        .ok_or(QuoteError::Overflow)?;
    let denominator = U256::from((reserve_out - amount_out) as u128)
        .checked_mul(U256::from(fee_factor as u128))
        .ok_or(QuoteError::Overflow)?;
    let quotient = numerator / denominator;
    let rounded = quotient + U256::from((numerator % denominator != U256::ZERO) as u8);
    if rounded > U256::from(i128::MAX as u128) {
        return Err(QuoteError::Overflow);
    }
    Ok(rounded.as_u128() as i128)
}

/// `10_000 - fee_bps`, rejecting fees of 100% or more (which would zero the
/// denominator of an exact-output quote).
fn fee_factor(fee_bps: u32) -> Result<i128, QuoteError> {
    if fee_bps as i128 >= BPS_DENOMINATOR {
        return Err(QuoteError::InvalidFee);
    }
    Ok(BPS_DENOMINATOR - fee_bps as i128)
}

/// Scoped-authorization test helpers (issue #314). Only compiled when the
/// `test-support` feature is enabled, which happens solely as a
/// dev-dependency of the contract crates.
#[cfg(feature = "test-support")]
pub mod test_support;

#[cfg(test)]
mod tests {
    use super::*;
    use soroban_sdk::{contract, contractimpl, symbol_short, testutils::Address as _, Env, String};

    #[contract]
    struct MetadataToken;

    #[contractimpl]
    impl MetadataToken {
        pub fn set_symbol(env: Env, symbol: String) {
            env.storage().instance().set(&symbol_short!("sym"), &symbol);
        }

        pub fn symbol(env: Env) -> String {
            env.storage().instance().get(&symbol_short!("sym")).expect("test symbol is set")
        }
    }

    fn register_token(env: &Env, symbol: &str) -> Address {
        let address = env.register(MetadataToken, ());
        MetadataTokenClient::new(env, &address).set_symbol(&String::from_str(env, symbol));
        address
    }

    #[test]
    fn test_derive_lp_metadata_deterministic_and_order_independent() {
        let env = Env::default();
        let token_a = register_token(&env, "XLM");
        let token_b = register_token(&env, "USDC");

        let (name_1, symbol_1) = derive_lp_metadata(&env, &token_a, &token_b);
        let (name_2, symbol_2) = derive_lp_metadata(&env, &token_b, &token_a);

        assert_eq!(name_1, name_2);
        assert_eq!(symbol_1, symbol_2);
        assert!(name_1.len() <= 32);
        assert!(symbol_1.len() <= 32);
    }

    #[test]
    fn test_derive_lp_metadata_distinct_for_different_pairs() {
        let env = Env::default();
        let token_a = Address::generate(&env);
        let token_b = Address::generate(&env);
        let token_c = Address::generate(&env);

        let (name_ab, symbol_ab) = derive_lp_metadata(&env, &token_a, &token_b);
        let (name_ac, symbol_ac) = derive_lp_metadata(&env, &token_a, &token_c);

        assert_ne!(name_ab, name_ac);
        assert_ne!(symbol_ab, symbol_ac);
    }

    #[test]
    fn test_derive_lp_metadata_uses_sanitized_truncated_token_symbols() {
        let env = Env::default();
        let token_a = register_token(&env, "☃a!bcdefghijkl");
        let token_b = register_token(&env, "usdc");

        let (name, symbol) = derive_lp_metadata(&env, &token_a, &token_b);
        let name_bytes: std::vec::Vec<u8> = name.to_bytes().iter().collect();
        let symbol_bytes: std::vec::Vec<u8> = symbol.to_bytes().iter().collect();
        let name_parts: std::vec::Vec<&[u8]> = name_bytes.split(|byte| *byte == b'-').collect();
        let symbol_parts: std::vec::Vec<&[u8]> = symbol_bytes.split(|byte| *byte == b'-').collect();
        let expected_token_order = |first: &[u8], second: &[u8]| {
            (first == b"ABCDE" && second == b"USDC") || (first == b"USDC" && second == b"ABCDE")
        };
        let expected_symbol_order = |first: &[u8], second: &[u8]| {
            (first == b"ABCDEFG" && second == b"USDC") || (first == b"USDC" && second == b"ABCDEFG")
        };

        assert_eq!(name_parts.len(), 4);
        assert_eq!(name_parts[0], b"LP");
        assert!(expected_token_order(name_parts[1], name_parts[2]));
        assert_eq!(name_parts[3].len(), 16);
        assert_eq!(symbol_parts.len(), 3);
        assert!(expected_symbol_order(symbol_parts[0], symbol_parts[1]));
        assert_eq!(symbol_parts[2].len(), 16);
        assert!(name.len() <= 32);
        assert!(symbol.len() <= 32);
        assert!(name_bytes.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-'));
        assert!(symbol_bytes.iter().all(|byte| byte.is_ascii_alphanumeric() || *byte == b'-'));
    }

    #[test]
    fn test_derive_lp_metadata_uses_long_hash_when_token_symbol_is_unavailable() {
        let env = Env::default();
        let token_a = register_token(&env, "XLM");
        let token_b = Address::generate(&env);

        let (name, symbol) = derive_lp_metadata(&env, &token_a, &token_b);
        assert_eq!(name.len(), 32);
        let symbol_bytes = symbol.to_bytes();

        assert_eq!(symbol.len(), 32);
        assert!(symbol_bytes
            .iter()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_lowercase()));
    }

    #[test]
    fn test_first_four_hash_bytes_do_not_determine_lp_symbol() {
        let env = Env::default();
        let token_0 = Address::from_string(&String::from_str(
            &env,
            "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABSC4",
        ));
        let token_1 = Address::from_string(&String::from_str(
            &env,
            "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAABX52DC5",
        ));
        let token_2 = Address::from_string(&String::from_str(
            &env,
            "CAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAACIFFFB6",
        ));
        let hash_1 = pair_hash(&env, &token_0, &token_1);
        let hash_2 = pair_hash(&env, &token_0, &token_2);

        assert_eq!(&hash_1[..4], &hash_2[..4]);
        assert_ne!(hash_1, hash_2);

        let (_, symbol_1) = derive_lp_metadata(&env, &token_0, &token_1);
        let (_, symbol_2) = derive_lp_metadata(&env, &token_0, &token_2);
        assert_ne!(symbol_1, symbol_2);
    }

    fn pair_hash(env: &Env, left: &Address, right: &Address) -> [u8; 32] {
        let (t0, t1) = if left < right { (left, right) } else { (right, left) };
        let mut data = Bytes::new(env);
        data.append(&t0.clone().to_xdr(env));
        data.append(&t1.clone().to_xdr(env));
        let hash: soroban_sdk::BytesN<32> = env.crypto().sha256(&data).into();
        hash.to_array()
    }
}

#[cfg(test)]
mod quote_input_amount_tests {
    use super::{quote_input_amount, QuoteError};

    #[test]
    fn exact_division_is_not_rounded_up() {
        // 1000 * 100 * 10_000 / ((1000 - 100) * 10_000) = 111.11.. -> 112, while a
        // zero-fee quote that divides exactly must not add a unit.
        assert_eq!(quote_input_amount(100, 1_000, 1_000, 0), Ok(112));
        assert_eq!(quote_input_amount(500, 1_000, 1_000, 0), Ok(1_000));
    }

    #[test]
    fn large_reserves_do_not_overflow() {
        // reserve_in * amount_out * 10_000 exceeds i128 here; the 256-bit path
        // must still return the exact quote instead of Overflow.
        let reserve = 10i128.pow(30);
        assert_eq!(quote_input_amount(reserve / 2, reserve, reserve, 0), Ok(reserve));
    }

    #[test]
    fn quote_that_exceeds_i128_reports_overflow() {
        assert_eq!(
            quote_input_amount(i128::MAX - 1, i128::MAX, i128::MAX, 0),
            Err(QuoteError::Overflow)
        );
    }
}
