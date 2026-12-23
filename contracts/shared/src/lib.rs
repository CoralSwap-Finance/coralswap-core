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

use ethnum::U256;
use soroban_sdk::{xdr::ToXdr, Address, Bytes, Env, String};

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

/// Standard prefix for pair-derived LP token names.
pub const LP_NAME_PREFIX: &str = "CORAL-SWAP-LP-";

/// Standard prefix for pair-derived LP token symbols.
pub const LP_SYMBOL_PREFIX: &str = "CLP-";

/// Derives deterministic pair metadata `(name, symbol)` from token pair addresses.
///
/// Standardizes LP token identification for wallets and indexers (issue #396):
/// - Name: `CORAL-SWAP-LP-<HEX8>` (22 characters, <= 32 char limit)
/// - Symbol: `CLP-<HEX8>` (12 characters, <= 32 char limit)
///
/// `<HEX8>` is the first 8 uppercase hexadecimal characters of the SHA-256 hash
/// of the canonical token pair addresses (`token_0 || token_1` where `token_0 < token_1`).
pub fn derive_lp_metadata(env: &Env, token_a: &Address, token_b: &Address) -> (String, String) {
    let (t0, t1) = if token_a < token_b { (token_a, token_b) } else { (token_b, token_a) };

    let mut salt_data = Bytes::new(env);
    salt_data.append(&t0.clone().to_xdr(env));
    salt_data.append(&t1.clone().to_xdr(env));
    let hash: soroban_sdk::BytesN<32> = env.crypto().sha256(&salt_data).into();
    let hash_array = hash.to_array();

    const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    let mut hex_bytes = [0u8; 8];
    for i in 0..4 {
        let byte = hash_array[i];
        hex_bytes[i * 2] = HEX_DIGITS[(byte >> 4) as usize];
        hex_bytes[i * 2 + 1] = HEX_DIGITS[(byte & 0x0F) as usize];
    }

    let mut name_buf = [0u8; 22];
    name_buf[..14].copy_from_slice(b"CORAL-SWAP-LP-");
    name_buf[14..22].copy_from_slice(&hex_bytes);
    let name_str = core::str::from_utf8(&name_buf).unwrap_or("CORAL-SWAP-LP");

    let mut symbol_buf = [0u8; 12];
    symbol_buf[..4].copy_from_slice(b"CLP-");
    symbol_buf[4..12].copy_from_slice(&hex_bytes);
    let symbol_str = core::str::from_utf8(&symbol_buf).unwrap_or("CLP");

    (String::from_str(env, name_str), String::from_str(env, symbol_str))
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
    /// The quote exceeds the supported integer range.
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

    let amount_in_with_fee = U256::from(amount_in as u128)
        .checked_mul(U256::from(fee_factor as u128))
        .ok_or(QuoteError::Overflow)?;
    let reserve_out = U256::from(reserve_out as u128);
    let denominator = U256::from(reserve_in as u128)
        .checked_mul(U256::from(BPS_DENOMINATOR as u128))
        .and_then(|reserve| reserve.checked_add(amount_in_with_fee))
        .ok_or(QuoteError::Overflow)?;

    let out = amount_in_with_fee
        .checked_mul(reserve_out)
        .map(|numerator| numerator / denominator)
        .unwrap_or_else(|| mul_div_floor(reserve_out, amount_in_with_fee, denominator));
    // Dust policy (issue 393): truncated zero outputs are typed errors.
    if out == U256::ZERO {
        return Err(QuoteError::Dust);
    }
    if out > U256::from(i128::MAX as u128) {
        return Err(QuoteError::Overflow);
    }
    Ok(out.as_u128() as i128)
}

fn mul_div_floor(a: U256, b: U256, denominator: U256) -> U256 {
    let one = U256::from(1u8);
    let two = U256::from(2u8);
    let mut quotient = U256::ZERO;
    let mut remainder = U256::ZERO;

    // Keep the product divided incrementally when its full value exceeds U256.
    for bit in (0..128).rev() {
        let mut partial = remainder * two;
        if (a >> bit) & one == one {
            partial += b;
        }
        quotient = quotient * two + partial / denominator;
        remainder = partial % denominator;
    }

    quotient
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
    use soroban_sdk::testutils::Address as _;

    #[test]
    fn test_derive_lp_metadata_deterministic_and_order_independent() {
        let env = Env::default();
        let token_a = Address::generate(&env);
        let token_b = Address::generate(&env);

        let (name_1, symbol_1) = derive_lp_metadata(&env, &token_a, &token_b);
        let (name_2, symbol_2) = derive_lp_metadata(&env, &token_b, &token_a);

        assert_eq!(name_1, name_2);
        assert_eq!(symbol_1, symbol_2);

        // Name format: CORAL-SWAP-LP-<HEX8> (length 22 <= 32)
        assert_eq!(name_1.len(), 22);
        // Symbol format: CLP-<HEX8> (length 12 <= 32)
        assert_eq!(symbol_1.len(), 12);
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

#[cfg(test)]
mod quote_output_amount_tests {
    use super::{quote_input_amount, quote_output_amount, QuoteError};
    use num_bigint::BigUint;
    use proptest::prelude::*;

    fn reference_output(
        amount_in: i128,
        reserve_in: i128,
        reserve_out: i128,
        fee_bps: u32,
    ) -> BigUint {
        let fee_factor = BigUint::from(10_000u32 - fee_bps);
        let amount_in_with_fee = BigUint::from(amount_in as u128) * &fee_factor;
        (&amount_in_with_fee * BigUint::from(reserve_out as u128))
            / (BigUint::from(reserve_in as u128) * 10_000u32 + amount_in_with_fee)
    }

    fn reference_input(
        amount_out: i128,
        reserve_in: i128,
        reserve_out: i128,
        fee_bps: u32,
    ) -> BigUint {
        let numerator =
            BigUint::from(reserve_in as u128) * BigUint::from(amount_out as u128) * 10_000u32;
        let denominator = BigUint::from((reserve_out - amount_out) as u128) * (10_000u32 - fee_bps);
        let quotient = &numerator / &denominator;
        quotient + BigUint::from((&numerator % denominator) != BigUint::from(0u8))
    }

    fn biguint_to_i128(value: &BigUint) -> i128 {
        let bytes = value.to_bytes_le();
        assert!(bytes.len() <= 16);
        let mut result = [0u8; 16];
        result[..bytes.len()].copy_from_slice(&bytes);
        u128::from_le_bytes(result) as i128
    }

    fn fraction_of(value: u128, numerator: u128, denominator: u128) -> u128 {
        (value / denominator) * numerator + (value % denominator) * numerator / denominator
    }

    #[test]
    fn large_18_decimal_quotes_match_big_integer_reference() {
        let cases = [
            (10i128.pow(19), 10i128.pow(24), 10i128.pow(24), 30),
            (10i128.pow(24), 10i128.pow(30), 10i128.pow(30), 30),
            (i128::MAX, i128::MAX, i128::MAX, 0),
        ];

        for (amount_in, reserve_in, reserve_out, fee_bps) in cases {
            let expected = reference_output(amount_in, reserve_in, reserve_out, fee_bps);
            let actual = quote_output_amount(amount_in, reserve_in, reserve_out, fee_bps).unwrap();
            assert_eq!(BigUint::from(actual as u128), expected);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 10_000,
            .. ProptestConfig::default()
        })]

        #[test]
        fn large_quotes_round_trip_without_overflow(
            reserve_in in 2u128..=10u128.pow(36),
            reserve_out in 2u128..=10u128.pow(36),
            amount_fraction in 1u128..=1_000_000,
            input_fraction in 1u128..=1_000_000,
            fee_bps in 0u32..=999,
        ) {
            let reserve_in = reserve_in as i128;
            let reserve_out = reserve_out as i128;
            let amount_out = (fraction_of(reserve_out as u128 - 1, amount_fraction, 2_000_000) + 1) as i128;
            let amount_in = (fraction_of(reserve_in as u128 - 1, input_fraction, 1_000_000) + 1) as i128;

            let expected_input =
                reference_input(amount_out, reserve_in, reserve_out, fee_bps);
            prop_assert!(expected_input <= BigUint::from(i128::MAX as u128));
            let quoted_input =
                quote_input_amount(amount_out, reserve_in, reserve_out, fee_bps);
            prop_assert_eq!(
                quoted_input,
                Ok(biguint_to_i128(&expected_input))
            );

            let round_trip =
                quote_output_amount(quoted_input.unwrap(), reserve_in, reserve_out, fee_bps);
            prop_assert!(round_trip.unwrap() >= amount_out);

            let expected_output =
                reference_output(amount_in, reserve_in, reserve_out, fee_bps);
            let quoted_output =
                quote_output_amount(amount_in, reserve_in, reserve_out, fee_bps);
            if expected_output == BigUint::from(0u8) {
                prop_assert_eq!(quoted_output, Err(QuoteError::Dust));
            } else {
                prop_assert_eq!(
                    quoted_output,
                    Ok(biguint_to_i128(&expected_output))
                );
            }
        }
    }
}
