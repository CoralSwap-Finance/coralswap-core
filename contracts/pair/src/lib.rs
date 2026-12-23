#![cfg_attr(not(test), no_std)]

#[cfg(test)]
extern crate std;

mod dynamic_fee;
pub mod errors;
mod events;
mod factory_client;
mod fee_decay;
mod flash_loan;
pub mod math;
mod oracle;
mod reentrancy;
mod storage;

#[cfg(test)]
mod test;

// Integration test for the limit-order fill lifecycle lives in
// `tests/limit_order_integration.rs` and exercises the LimitOrder contract,
// Router, Factory, and Pair together: a user places an order, market price is
// moved via swaps, a keeper calls `fill_order`, and the test verifies the exact
// token balances of the User, Keeper, and LimitOrder contract afterwards. It
// also covers failure modes such as a keeper attempting to fill before the
// target price is met.

use dynamic_fee::{compute_fee_bps, DEFAULT_STALE_LEDGER_THRESHOLD};
use errors::PairError;
use events::PairEvents;
use factory_client::FactoryClient;
use math::MINIMUM_LIQUIDITY;
use coralswap_shared::FeeParamsUpdate;
use soroban_sdk::{
    contract, contractclient, contracterror, contractimpl, contracttype, symbol_short,
    token::TokenClient, Address, Bytes, Env, Symbol,
};
use storage::{
    get_fee_state, get_frozen, get_lp_token_paused, get_pair_state, get_pending_lp,
    get_pending_lp_total, set_fee_state, set_frozen, set_lp_token_paused, set_pair_state,
    set_pending_lp, set_pending_lp_total, set_reentrancy_guard, FeeState, ReentrancyGuard,
};

/// Error surface of the LP-token client declared above.
///
/// The pair never inspects these variants — [`set_lp_token_paused`] maps any
/// inner error to [`PairError::LpTokenRejected`]. They exist only to satisfy the
/// `contractclient` macro, and are declared separately from `PairError` so the
/// two contracts' numeric codes can never be conflated at a call site.
///
/// The discriminants mirror `coralswap_lp_token::LpTokenError` for readability;
/// the pair cannot depend on that crate's error type without importing the
/// whole token contract into the pair's build graph.
#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum LpTokenClientError {
    NotInitialized = 201,
    Unauthorized = 202,
    ContractPaused = 207,
}

#[contractclient(name = "LpTokenClient")]
pub trait LpTokenInterface {
    fn mint(env: Env, to: Address, amount: i128);
    fn burn(env: Env, from: Address, amount: i128);
    fn total_supply(env: Env) -> i128;
    fn is_paused(env: Env) -> bool;
    fn pause(env: Env) -> Result<(), LpTokenClientError>;
    fn unpause(env: Env) -> Result<(), LpTokenClientError>;
}

/// Returns `true` when the pair's LP token is currently paused (issue #313).
///
/// This reads through to the LP token, so it is authoritative. It is a view and
/// not on the mint/burn/swap path, so the nested call is affordable here; the
/// hot path uses the cached flag instead — see [`ensure_lp_token_not_paused`].
fn lp_token_is_paused(env: &Env, lp_token: &Address) -> bool {
    LpTokenClient::new(env, lp_token).try_is_paused().unwrap_or(Ok(false)).unwrap_or(false)
}

/// Guard for every path that changes LP supply, and for `swap`.
///
/// Returns [`PairError::LpTokenPaused`] so a caller can tell an intentional
/// pause apart from an arithmetic failure, which is worth a lot more to clients
/// and indexers than the raw nested error the LP token would otherwise produce.
///
/// # This is a hint; the LP token is the authority
///
/// The flag is read from the pair's own storage rather than from the token. That
/// matters for cost: a contract call is a nested sub-invocation, and paying for
/// one on every `swap` — the hottest function in the protocol — is a real
/// fraction of its budget. So the pair caches what it last applied in
/// [`set_lp_token_paused`] and reads that.
///
/// The cache can only go stale in one direction, and only if the LP token's
/// admin is transferred off the pair: the new admin can pause the token directly
/// without the pair learning. Even then nothing unsafe happens — the nested
/// `mint` / `burn` still reverts inside the LP token, and this guard merely
/// reports it as [`PairError::LpTokenRejected`] instead of
/// [`PairError::LpTokenPaused`]. A stale `true` is likewise impossible, since
/// only the pair writes this key.
fn ensure_lp_token_not_paused(env: &Env) -> Result<(), PairError> {
    if get_lp_token_paused(env) {
        return Err(PairError::LpTokenPaused);
    }
    Ok(())
}

/// Guard for the price-moving and value-creating entry points (`swap`, `mint`,
/// `mint_with_one_token`, `burn_single_side`, `flash_loan`) while the pool is
/// frozen. A proportional `burn` is deliberately not guarded: it moves no price
/// and lets LPs withdraw their share during an incident, so a freeze can never
/// lock funds in the pool.
///
/// Returns [`PairError::ContractFrozen`] so an incident-response freeze is
/// distinguishable at the call site from an LP-token pause, an authorization
/// failure, or an arithmetic error.
///
/// The flag is the pair's own copy: `Factory::freeze_pair` sets it through
/// [`Pair::set_frozen`], and both writes land in the same transaction, so the
/// copy can never disagree with the factory's registry. Reading it locally
/// keeps a nested sub-invocation off the `swap` / `mint` hot path.
fn ensure_not_frozen(env: &Env) -> Result<(), PairError> {
    if get_frozen(env) {
        return Err(PairError::ContractFrozen);
    }
    Ok(())
}

/// Highest value any dynamic-fee bound may take: 100% in basis points
/// (issue #327).
const MAX_FEE_BPS: u32 = 10_000;

/// Version of the fee model reported by `Pair::get_fee_state`.
///
/// Version 1: every fee value is an integer number of basis points
/// (1 bps = 0.01%).
pub const FEE_MODEL_VERSION: u32 = 1;

/// Fee configuration returned by `Pair::get_fee_state`.
#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FeeStateView {
    /// Fee model version; tells clients how to interpret the fee fields.
    pub fee_model_version: u32,
    pub current_fee_bps: u32,
    pub baseline_fee_bps: u32,
    pub min_fee_bps: u32,
    pub max_fee_bps: u32,
}

#[contract]
pub struct Pair;

#[contractimpl]
impl Pair {
    // ─────────────────────────────────────────
    // Initialize
    // ─────────────────────────────────────────

    pub fn initialize(
        env: Env,
        factory: Address,
        token_a: Address,
        token_b: Address,
        lp_token: Address,
    ) -> Result<(), PairError> {
        // 1. Double-init guard
        if get_pair_state(&env).is_some() {
            return Err(PairError::AlreadyInitialized);
        }

        // 2. Identical-token guard
        if token_a == token_b {
            return Err(PairError::InvalidInput);
        }

        // A pool token must never be a contract identity controlled by this
        // deployment or by an existing pool from the same factory. Otherwise
        // reserve accounting can become circular or self-referential.
        if token_a == factory
            || token_b == factory
            || token_a == env.current_contract_address()
            || token_b == env.current_contract_address()
            || token_a == lp_token
            || token_b == lp_token
        {
            return Err(PairError::InvalidInput);
        }

        let factory_client = FactoryClient::new(&env, &factory);
        let token_is_known_contract = |token: &Address| {
            factory_client.try_is_pair(token).is_ok_and(|result| result.unwrap_or(false))
                || factory_client.try_is_lp_token(token).is_ok_and(|result| result.unwrap_or(false))
        };
        if token_is_known_contract(&token_a) || token_is_known_contract(&token_b) {
            return Err(PairError::InvalidInput);
        }

        let state = storage::PairStorage {
            factory,
            token_a,
            token_b,
            lp_token,
            reserve_a: 0,
            reserve_b: 0,
            block_timestamp_last: env.ledger().timestamp(),
            k_last: 0,
        };

        set_pair_state(&env, &state);

        // 4. Initialize FeeState with sane defaults
        let fee_state = FeeState {
            vol_accumulator: 0,
            ema_alpha: 10_000_000_000_000, // 10% of SCALE (1e14)
            baseline_fee_bps: 30,
            min_fee_bps: 10,
            max_fee_bps: 100,
            ramp_up_multiplier: 2,
            cooldown_divisor: 2,
            last_fee_update: 0,
            decay_threshold_blocks: 100,
            stale_threshold: DEFAULT_STALE_LEDGER_THRESHOLD,
        };
        set_fee_state(&env, &fee_state);

        // 5. Initialize ReentrancyGuard as unlocked
        set_reentrancy_guard(&env, &ReentrancyGuard { locked: false });

        // 6. Extend instance storage TTL (~7 days at 5s/ledger)
        Self::extend_instance_ttl(&env);

        Ok(())
    }

    fn extend_instance_ttl(env: &Env) {
        // Single source of truth: shared TTL policy (issue #390).
        // INSTANCE_TTL_THRESHOLD = 60_480 (~3.5 days), EXTEND_TO = 120_960 (~7 days).
        coralswap_shared::extend_instance_ttl(env);
    }

    // ─────────────────────────────────────────
    // Mint
    // ─────────────────────────────────────────

    pub fn mint(env: Env, to: Address) -> Result<i128, PairError> {
        to.require_auth();

        let _guard = reentrancy::ReentrancyGuard::acquire(&env)?;

        // A frozen pool accepts no deposits at all (incident response).
        ensure_not_frozen(&env)?;

        let mut state = get_pair_state(&env).ok_or(PairError::NotInitialized)?;
        let contract = env.current_contract_address();

        // A paused LP token must not be able to accept deposits (issue #313).
        ensure_lp_token_not_paused(&env)?;

        let balance_a = TokenClient::new(&env, &state.token_a).balance(&contract);
        let balance_b = TokenClient::new(&env, &state.token_b).balance(&contract);

        let amount_a = balance_a.checked_sub(state.reserve_a).ok_or(PairError::InvalidInput)?;

        let amount_b = balance_b.checked_sub(state.reserve_b).ok_or(PairError::InvalidInput)?;

        // Minimum-reserve / dust policy (issue 393): reject 1-stroop style
        // deposits that fragment state. Both sides must meet MINIMUM_RESERVE.
        if amount_a < coralswap_shared::MINIMUM_RESERVE
            || amount_b < coralswap_shared::MINIMUM_RESERVE
        {
            return Err(PairError::DustAmount);
        }

        let lp_client = LpTokenClient::new(&env, &state.lp_token);
        let total_supply = lp_client.total_supply();

        let liquidity;

        if total_supply == 0 {
            liquidity = math::initial_liquidity(amount_a, amount_b)?;

            lp_client.mint(&contract, &MINIMUM_LIQUIDITY);
        } else {
            liquidity = math::subsequent_liquidity(
                amount_a,
                amount_b,
                state.reserve_a,
                state.reserve_b,
                total_supply,
            )?;
        }

        if liquidity <= 0 {
            return Err(PairError::InsufficientLiquidityMinted);
        }
        // User-facing LP floor (issue 393): subsequent mints must issue at
        // least MIN_LIQUIDITY_FOR_USER to avoid dust LP positions.
        if liquidity < coralswap_shared::MIN_LIQUIDITY_FOR_USER {
            return Err(PairError::DustAmount);
        }

        lp_client.mint(&to, &liquidity);

        state.reserve_a = balance_a;
        state.reserve_b = balance_b;
        state.k_last = balance_a.checked_mul(balance_b).ok_or(PairError::Overflow)?;

        state.block_timestamp_last = env.ledger().timestamp();

        set_pair_state(&env, &state);
        Self::extend_instance_ttl(&env);

        PairEvents::mint(&env, &to, amount_a, amount_b);

        Ok(liquidity)
    }

    // ─────────────────────────────────────────
    // Mint with one token (single-sided deposit)
    // ─────────────────────────────────────────

    /// Adds liquidity using a single input token.
    ///
    /// Standard `mint()` requires the caller to provide both tokens in the
    /// exact current pool ratio, which is impractical for most users.
    /// `mint_with_one_token` accepts a single token, internally swaps the
    /// optimal portion to obtain the complementary token, then mints LP tokens
    /// — all atomically in a single transaction.
    ///
    /// # Algorithm
    ///
    /// 1. `to.require_auth()` and acquire reentrancy guard.
    /// 2. Validate inputs and identify the swap direction.
    /// 3. Compute the optimal swap amount `swap_in` using the closed-form
    ///    quadratic solution that minimises price impact:
    ///    ```text
    ///    discriminant = R * (R * f² + 4 * f * S * 10_000)
    ///    swap_in = ( sqrt(discriminant) - R * f ) / (2 * f)
    ///    ```
    ///    where `R = reserve_in`, `S = amount`, `f = 10_000 - fee_bps`.
    /// 4. Transfer `amount` of `token_in` from `to` into this contract.
    /// 5. Execute the internal swap: send `swap_in` of `token_in` out, receive
    ///    `swap_out` of `token_out` back. Updates reserves via `swap_inner`.
    /// 6. The post-swap balances of `(amount - swap_in, swap_out)` are now
    ///    proportional to the updated reserves. Call `mint()` logic directly
    ///    to issue LP tokens to `to`.
    /// 7. Enforce `min_lp_out` slippage protection.
    /// 8. Emit `PairEvents::mint_single_side`.
    ///
    /// # Arguments
    /// - `token_in`   — Either `token_a` or `token_b` of this pair.
    /// - `amount`     — Total amount of `token_in` the caller is depositing.
    /// - `min_lp_out` — Minimum LP tokens the caller will accept (slippage guard).
    ///
    /// # Returns
    /// The number of LP tokens minted to `to`.
    ///
    /// # Errors
    /// | Error                        | Condition                                     |
    /// |------------------------------|-----------------------------------------------|
    /// | `NotInitialized`             | Pair not yet initialised                      |
    /// | `InvalidInput`               | `amount ≤ 0`, `min_lp_out ≤ 0`, or           |
    /// |                              | `token_in` is not one of the pair's tokens    |
    /// | `InsufficientLiquidity`      | Pool has no reserves (first deposit via this  |
    /// |                              | function is not supported)                    |
    /// | `Overflow`                   | Arithmetic overflow in split computation      |
    /// | `SlippageExceeded`           | LP minted < `min_lp_out`                      |
    /// | `Locked`                     | Reentrancy detected                           |
    pub fn mint_with_one_token(
        env: Env,
        to: Address,
        token_in: Address,
        amount: i128,
        min_lp_out: i128,
    ) -> Result<i128, PairError> {
        to.require_auth();

        let _guard = reentrancy::ReentrancyGuard::acquire(&env)?;

        // A frozen pool refuses the deposit and the internal swap leg alike.
        ensure_not_frozen(&env)?;

        // ── 1. Load state ────────────────────────────────────────────────────
        let state = get_pair_state(&env).ok_or(PairError::NotInitialized)?;
        let fee_state = get_fee_state(&env).ok_or(PairError::NotInitialized)?;

        // A paused LP token must not be able to accept deposits (issue #313).
        // Checked before the swap and the transfer, so no user funds move.
        ensure_lp_token_not_paused(&env)?;

        // ── 2. Validate inputs ────────────────────────────────────────────────
        if amount <= 0 {
            return Err(PairError::InvalidInput);
        }
        if min_lp_out <= 0 {
            return Err(PairError::InvalidInput);
        }

        // Determine swap direction: which token is coming in and which goes out.
        let token_in_is_a = if token_in == state.token_a {
            true
        } else if token_in == state.token_b {
            false
        } else {
            return Err(PairError::InvalidInput);
        };

        // Both reserves must be non-zero; first deposit must use the standard mint().
        let reserve_in = if token_in_is_a { state.reserve_a } else { state.reserve_b };
        let reserve_out = if token_in_is_a { state.reserve_b } else { state.reserve_a };

        if reserve_in <= 0 || reserve_out <= 0 {
            return Err(PairError::InsufficientLiquidity);
        }

        // ── 3. Compute optimal swap split ────────────────────────────────────
        let fee_bps = dynamic_fee::compute_fee_bps(&fee_state);
        let swap_in = math::compute_swap_in_for_single_side(reserve_in, amount, fee_bps)?;

        // swap_in must be positive and strictly less than amount.
        if swap_in <= 0 || swap_in >= amount {
            return Err(PairError::InvalidInput);
        }

        // ── 4. Pull the full amount from caller into this contract ────────────
        let contract = env.current_contract_address();
        TokenClient::new(&env, &token_in).transfer(&to, &contract, &amount);

        // ── 5. Execute internal swap: token_in → token_out ───────────────────
        //
        // swap_inner expects the *output* amounts (Uniswap V2 style). We give it
        // the amount we want to receive, i.e. the token_out side. We must first
        // compute how much token_out we receive for `swap_in` of token_in.
        //
        // Constant-product formula:
        //   swap_out = swap_in * fee_factor * reserve_out
        //              / (reserve_in * 10_000 + swap_in * fee_factor)
        let swap_out = math::get_amount_out(swap_in, reserve_in, reserve_out, fee_bps)?;

        if swap_out <= 0 {
            return Err(PairError::InsufficientLiquidity);
        }

        // ── The deposit that will go into the pool after the swap ─────────────
        //
        // After the swap:
        //   token_in  we keep: amount - swap_in   (this is our deposit_in)
        //   token_out received: swap_out            (this is our deposit_out)
        //
        // We compute these now, before swap_inner updates the reserves.
        let deposit_in = amount.checked_sub(swap_in).ok_or(PairError::Overflow)?;
        let deposit_out = swap_out;

        if deposit_in <= 0 || deposit_out <= 0 {
            return Err(PairError::InsufficientLiquidityMinted);
        }

        // Invoke swap_inner with the contract itself as `to` so the received
        // token_out lands in the contract's balance, ready for the mint step.
        // swap_inner reads the pair state fresh from storage and enforces the
        // k-invariant, so we pass the amounts in (amount_a_out, amount_b_out)
        // order according to which side is being received.
        if token_in_is_a {
            // Swapping A → B: receive swap_out of token_b
            Self::swap_inner(&env, 0, swap_out, &contract)?;
        } else {
            // Swapping B → A: receive swap_out of token_a
            Self::swap_inner(&env, swap_out, 0, &contract)?;
        }

        // ── 6. Mint LP tokens using the now-balanced contract balances ───────
        //
        // After the swap the contract holds:
        //   token_in  balance: amount - swap_in   (deposit remainder)
        //   token_out balance: swap_out            (received from swap)
        //
        // These are proportional to the post-swap reserves, so we compute LP
        // tokens directly from deposit_in / deposit_out against the updated
        // reserves. We re-read the pair state written by swap_inner.
        //
        // We call the mint logic directly (not via cross-contract call) to avoid
        // a re-entrant self-invocation — the reentrancy guard is already held.
        //
        // Re-read state since swap_inner wrote updated reserves.
        let post_swap_state = get_pair_state(&env).ok_or(PairError::NotInitialized)?;

        // Map deposit amounts to (deposit_a, deposit_b) in pair storage order.
        let (deposit_a, deposit_b) =
            if token_in_is_a { (deposit_in, deposit_out) } else { (deposit_out, deposit_in) };

        let lp_client = LpTokenClient::new(&env, &post_swap_state.lp_token);
        let total_supply = lp_client.total_supply();

        // total_supply must be > 0 because the pool already has reserves —
        // first-deposit through this function is rejected above.
        if total_supply == 0 {
            return Err(PairError::InsufficientLiquidityMinted);
        }

        let lp_minted = math::subsequent_liquidity(
            deposit_a,
            deposit_b,
            post_swap_state.reserve_a,
            post_swap_state.reserve_b,
            total_supply,
        )?;

        if lp_minted <= 0 {
            return Err(PairError::InsufficientLiquidityMinted);
        }
        // Dust policy (issue 393): single-sided mints must also clear the LP floor.
        if lp_minted < coralswap_shared::MIN_LIQUIDITY_FOR_USER {
            return Err(PairError::DustAmount);
        }

        // ── 7. Slippage protection ────────────────────────────────────────────
        if lp_minted < min_lp_out {
            return Err(PairError::SlippageExceeded);
        }

        // ── 8. Mint LP tokens to caller and update reserves ───────────────────
        lp_client.mint(&to, &lp_minted);

        // Update reserves: post-swap reserves + the deposit amounts.
        let new_reserve_a =
            post_swap_state.reserve_a.checked_add(deposit_a).ok_or(PairError::Overflow)?;
        let new_reserve_b =
            post_swap_state.reserve_b.checked_add(deposit_b).ok_or(PairError::Overflow)?;

        let mut updated_state = post_swap_state;
        updated_state.reserve_a = new_reserve_a;
        updated_state.reserve_b = new_reserve_b;
        updated_state.k_last =
            new_reserve_a.checked_mul(new_reserve_b).ok_or(PairError::Overflow)?;
        updated_state.block_timestamp_last = env.ledger().timestamp();

        set_pair_state(&env, &updated_state);
        Self::extend_instance_ttl(&env);

        // ── 9. Emit event ─────────────────────────────────────────────────────
        PairEvents::mint_single_side(&env, &to, &token_in, amount, swap_in, lp_minted);

        Ok(lp_minted)
    }

    // ─────────────────────────────────────────
    // Burn
    // ─────────────────────────────────────────

    /// Moves `amount` LP tokens from `from` into the pair and attributes them to
    /// `from`, ready for a later [`Pair::burn`] by the same address.
    ///
    /// This is the concurrency-safe way to stage a withdrawal (issue #363):
    /// because the LP is *attributed*, another user's `burn` — or a second
    /// deposit that lands between this call and the caller's own `burn` — can
    /// never consume it. A bare LP `transfer` to the pair carries no owner
    /// information, so it cannot be protected this way.
    ///
    /// Requires authorization from `from`. Multiple deposits accumulate.
    ///
    /// # Errors
    /// `InvalidInput` for a non-positive `amount` or `from` being the pair
    /// itself (which would let the locked seed be re-attributed);
    /// `LpTokenPaused` while the LP token is paused; `Locked` on reentrancy.
    pub fn deposit_lp(env: Env, from: Address, amount: i128) -> Result<(), PairError> {
        from.require_auth();

        let _guard = reentrancy::ReentrancyGuard::acquire(&env)?;

        let state = get_pair_state(&env).ok_or(PairError::NotInitialized)?;
        let contract = env.current_contract_address();

        ensure_lp_token_not_paused(&env)?;

        if amount <= 0 || from == contract {
            return Err(PairError::InvalidInput);
        }

        TokenClient::new(&env, &state.lp_token).transfer(&from, &contract, &amount);

        let pending = get_pending_lp(&env, &from).checked_add(amount).ok_or(PairError::Overflow)?;
        let total = get_pending_lp_total(&env).checked_add(amount).ok_or(PairError::Overflow)?;
        set_pending_lp(&env, &from, pending);
        set_pending_lp_total(&env, total);
        Self::extend_instance_ttl(&env);

        Ok(())
    }

    /// LP tokens `who` has staged via [`Pair::deposit_lp`] and not yet burned.
    pub fn pending_lp(env: Env, who: Address) -> i128 {
        get_pending_lp(&env, &who)
    }

    /// Burns LP tokens held by the pair on behalf of `to` and pays out the
    /// underlying reserves to `to`.
    ///
    /// # LP attribution (issue #363)
    ///
    /// The pair holds LP that does not belong to `to`: the permanent
    /// `MINIMUM_LIQUIDITY` seed, and any LP other users have staged for their own
    /// burn. Only LP attributable to the caller is redeemed:
    ///
    /// 1. If `to` has staged LP via [`Pair::deposit_lp`], exactly that amount is
    ///    burned and nothing else.
    /// 2. Otherwise (a raw LP `transfer` to the pair, as UniswapV2 does) the
    ///    *unattributed* remainder is burned:
    ///    `balance - MINIMUM_LIQUIDITY - total staged by everyone`. Raw
    ///    transfers carry no owner, so the first caller claims them; use
    ///    `deposit_lp` (as the router does) whenever more than one withdrawal
    ///    may be in flight.
    ///
    /// The seed and other users' staged LP are never touched.
    pub fn burn(env: Env, to: Address) -> Result<(i128, i128), PairError> {
        to.require_auth();

        let _guard = reentrancy::ReentrancyGuard::acquire(&env)?;

        // Deliberately open while the pool is frozen: a proportional exit moves
        // no price, and LPs must always be able to withdraw (see `set_frozen`).

        let mut state = get_pair_state(&env).ok_or(PairError::NotInitialized)?;
        let contract = env.current_contract_address();

        // A paused LP token must not be able to release reserves (issue #313).
        ensure_lp_token_not_paused(&env)?;

        let lp_balance = TokenClient::new(&env, &state.lp_token).balance(&contract);

        let total_supply = LpTokenClient::new(&env, &state.lp_token).total_supply();

        if total_supply == 0 {
            return Err(PairError::InsufficientLiquidityBurned);
        }

        // Exclude the MINIMUM_LIQUIDITY seed from burn accounting. The seed is permanently
        // locked in the contract and must not be redeemable. Only LP tokens above the seed
        // amount represent claimable reserves.
        let burnable_supply =
            total_supply.checked_sub(MINIMUM_LIQUIDITY).ok_or(PairError::Overflow)?;

        if burnable_supply == 0 {
            return Err(PairError::InsufficientLiquidityBurned);
        }

        let pending = get_pending_lp(&env, &to);
        let pending_total = get_pending_lp_total(&env);
        let burn_lp = if pending > 0 {
            pending
        } else {
            lp_balance
                .checked_sub(MINIMUM_LIQUIDITY)
                .and_then(|v| v.checked_sub(pending_total))
                .ok_or(PairError::InsufficientLiquidityBurned)?
        };

        if burn_lp <= 0 {
            return Err(PairError::InsufficientLiquidityBurned);
        }

        let (amount_a, amount_b) =
            math::burn_amounts(burn_lp, state.reserve_a, state.reserve_b, burnable_supply)?;

        if amount_a <= 0 || amount_b <= 0 {
            return Err(PairError::InsufficientLiquidityBurned);
        }
        // Dust policy (issue 393): payouts below the reserve floor are rejected,
        // and the pool must retain at least MINIMUM_RESERVE per side.
        if amount_a < coralswap_shared::MINIMUM_RESERVE
            || amount_b < coralswap_shared::MINIMUM_RESERVE
        {
            return Err(PairError::DustAmount);
        }
        let reserve_a_after = state.reserve_a.checked_sub(amount_a).ok_or(PairError::Overflow)?;
        let reserve_b_after = state.reserve_b.checked_sub(amount_b).ok_or(PairError::Overflow)?;
        if (reserve_a_after > 0 && reserve_a_after < coralswap_shared::MINIMUM_RESERVE)
            || (reserve_b_after > 0 && reserve_b_after < coralswap_shared::MINIMUM_RESERVE)
        {
            return Err(PairError::DustAmount);
        }

        LpTokenClient::new(&env, &state.lp_token).burn(&contract, &burn_lp);

        if pending > 0 {
            set_pending_lp(&env, &to, 0);
            set_pending_lp_total(&env, pending_total - pending);
        }

        TokenClient::new(&env, &state.token_a).transfer(&contract, &to, &amount_a);

        TokenClient::new(&env, &state.token_b).transfer(&contract, &to, &amount_b);

        state.reserve_a = state.reserve_a.checked_sub(amount_a).ok_or(PairError::Overflow)?;

        state.reserve_b = state.reserve_b.checked_sub(amount_b).ok_or(PairError::Overflow)?;

        state.k_last = state.reserve_a.checked_mul(state.reserve_b).ok_or(PairError::Overflow)?;

        state.block_timestamp_last = env.ledger().timestamp();

        set_pair_state(&env, &state);
        Self::extend_instance_ttl(&env);

        PairEvents::burn(&env, &to, amount_a, amount_b, &to);

        Ok((amount_a, amount_b))
    }

    // ─────────────────────────────────────────
    // Burn single-side
    // ─────────────────────────────────────────

    pub fn burn_single_side(
        env: Env,
        to: Address,
        lp_amount: i128,
        preferred_token: Address,
        min_amount_out: i128,
    ) -> Result<i128, PairError> {
        to.require_auth();

        let _guard = reentrancy::ReentrancyGuard::acquire(&env)?;

        // A frozen pool releases no reserves (incident response).
        ensure_not_frozen(&env)?;

        let mut state = get_pair_state(&env).ok_or(PairError::NotInitialized)?;
        let fee_state = get_fee_state(&env).ok_or(PairError::NotInitialized)?;

        // A paused LP token must not be able to release reserves (issue #313).
        ensure_lp_token_not_paused(&env)?;

        if lp_amount <= 0 || min_amount_out <= 0 {
            return Err(PairError::InvalidInput);
        }

        let prefer_a = if preferred_token == state.token_a {
            true
        } else if preferred_token == state.token_b {
            false
        } else {
            return Err(PairError::InvalidInput);
        };

        let lp_client = LpTokenClient::new(&env, &state.lp_token);
        let total_supply = lp_client.total_supply();

        if total_supply == 0 {
            return Err(PairError::InsufficientLiquidityBurned);
        }

        // Burn LP from caller (total_supply read before burn)
        lp_client.burn(&to, &lp_amount);

        // Exclude the MINIMUM_LIQUIDITY seed from burn accounting. The seed is permanently
        // locked and must not be redeemable.
        let burnable_supply =
            total_supply.checked_sub(MINIMUM_LIQUIDITY).ok_or(PairError::Overflow)?;

        if burnable_supply == 0 {
            return Err(PairError::InsufficientLiquidityBurned);
        }

        let share_a = lp_amount
            .checked_mul(state.reserve_a)
            .ok_or(PairError::Overflow)?
            .checked_div(burnable_supply)
            .ok_or(PairError::Overflow)?;

        let share_b = lp_amount
            .checked_mul(state.reserve_b)
            .ok_or(PairError::Overflow)?
            .checked_div(burnable_supply)
            .ok_or(PairError::Overflow)?;

        if share_a <= 0 || share_b <= 0 {
            return Err(PairError::InsufficientLiquidityBurned);
        }

        let (share_preferred, share_unwanted, reserve_preferred, reserve_unwanted) = if prefer_a {
            (share_a, share_b, state.reserve_a, state.reserve_b)
        } else {
            (share_b, share_a, state.reserve_b, state.reserve_a)
        };

        // Post-burn reserves are the baseline for the internal swap
        let reserve_preferred_post_burn =
            reserve_preferred.checked_sub(share_preferred).ok_or(PairError::Overflow)?;
        let reserve_unwanted_post_burn =
            reserve_unwanted.checked_sub(share_unwanted).ok_or(PairError::Overflow)?;

        let fee_bps = dynamic_fee::compute_fee_bps(&fee_state);

        // Same quote math as swaps and the router (shared implementation).
        // A dust-sized swap leg is tolerated here and simply yields 0 out.
        // With the preferred side already drained by the burn there is nothing to
        // swap into, so the leg yields 0 (the shared quote rejects a 0 reserve).
        let swap_out = if reserve_preferred_post_burn == 0 {
            0
        } else {
            match math::get_amount_out(
                share_unwanted,
                reserve_unwanted_post_burn,
                reserve_preferred_post_burn,
                fee_bps,
            ) {
                Ok(out) => out,
                Err(PairError::DustAmount) => 0,
                Err(err) => return Err(err),
            }
        };
        let fee_bps = fee_bps as i128;

        let total_out = share_preferred.checked_add(swap_out).ok_or(PairError::Overflow)?;

        if total_out < min_amount_out {
            return Err(PairError::SlippageExceeded);
        }

        // Final reserves: unwanted is net-unchanged (burned share re-enters as swap input)
        let reserve_preferred_final =
            reserve_preferred_post_burn.checked_sub(swap_out).ok_or(PairError::Overflow)?;
        let reserve_unwanted_final = reserve_unwanted;

        // K invariant check against post-burn baseline (swap leg must not violate K)
        let k_before = reserve_preferred_post_burn
            .checked_mul(reserve_unwanted_post_burn)
            .ok_or(PairError::Overflow)?
            .checked_mul(100_000_000)
            .ok_or(PairError::Overflow)?;

        let balance_preferred_adj = reserve_preferred_final
            .checked_mul(math::BPS_DENOMINATOR)
            .ok_or(PairError::Overflow)?;

        let balance_unwanted_adj = reserve_unwanted_final
            .checked_mul(math::BPS_DENOMINATOR)
            .ok_or(PairError::Overflow)?
            .checked_sub(share_unwanted.checked_mul(fee_bps).ok_or(PairError::Overflow)?)
            .ok_or(PairError::Overflow)?;

        let k_after =
            balance_preferred_adj.checked_mul(balance_unwanted_adj).ok_or(PairError::Overflow)?;

        if k_after < k_before {
            return Err(PairError::InvalidK);
        }

        let contract = env.current_contract_address();
        TokenClient::new(&env, &preferred_token).transfer(&contract, &to, &total_out);

        if prefer_a {
            state.reserve_a = reserve_preferred_final;
            state.reserve_b = reserve_unwanted_final;
        } else {
            state.reserve_a = reserve_unwanted_final;
            state.reserve_b = reserve_preferred_final;
        }

        state.k_last = state.reserve_a.checked_mul(state.reserve_b).ok_or(PairError::Overflow)?;
        state.block_timestamp_last = env.ledger().timestamp();

        set_pair_state(&env, &state);
        Self::extend_instance_ttl(&env);

        PairEvents::burn_single_side(&env, &to, lp_amount, &preferred_token, total_out);

        Ok(total_out)
    }

    // ─────────────────────────────────────────
    // Swap
    // ─────────────────────────────────────────

    pub fn swap(
        env: Env,
        amount_a_out: i128,
        amount_b_out: i128,
        to: Address,
    ) -> Result<(), PairError> {
        let _guard = reentrancy::ReentrancyGuard::acquire(&env)?;
        // A frozen pool trades nothing (incident response). Checked here rather
        // than in `swap_inner` so each operation pays for exactly one read.
        ensure_not_frozen(&env)?;
        Self::swap_inner(&env, amount_a_out, amount_b_out, &to)
    }

    // ─────────────────────────────────────────
    // Flash loan
    // ─────────────────────────────────────────

    /// Borrows `amount_a` / `amount_b` from pool reserves, invokes `receiver.on_flash_loan`,
    /// then verifies repayment (principal + fee) before returning.
    ///
    /// When both `amount_a == 0` and `amount_b == 0`, this call completes as a clean
    /// no-op: no tokens are transferred, no receiver callback is invoked, and `Ok(())` is returned.
    pub fn flash_loan(
        env: Env,
        receiver: Address,
        amount_a: i128,
        amount_b: i128,
        data: Bytes,
    ) -> Result<(), PairError> {
        // A frozen pool lends nothing, including zero-amount no-op calls: the
        // freeze is an incident halt, and a caller that reaches this entry
        // point while frozen must be told so.
        ensure_not_frozen(&env)?;
        flash_loan::execute_flash_loan(&env, &receiver, amount_a, amount_b, &data)?;
        Self::extend_instance_ttl(&env);
        Ok(())
    }

    // ─────────────────────────────────────────
    // Views
    // ─────────────────────────────────────────

    /// Returns the pair's protocol version (issue #383).
    ///
    /// The pair is deployed from a pinned WASM hash by the factory, so its
    /// version is the implementation constant
    /// [`coralswap_shared::PROTOCOL_VERSION`] rather than stored state.
    pub fn version(_env: Env) -> u32 {
        coralswap_shared::PROTOCOL_VERSION
    }

    /// Returns (reserve_a, reserve_b, block_timestamp_last).
    pub fn get_reserves(env: Env) -> Result<(i128, i128, u64), PairError> {
        let state = get_pair_state(&env).ok_or(PairError::NotInitialized)?;
        Ok((state.reserve_a, state.reserve_b, state.block_timestamp_last))
    }

    /// Consults the oracle for a TWAP over a given window.
    pub fn consult_twap(
        env: Env,
        window_ledgers: u32,
    ) -> Result<(i128, i128), errors::OracleError> {
        oracle::consult_twap(&env, window_ledgers)
    }

    /// Returns the LP token address.
    pub fn lp_token(env: Env) -> Result<Address, PairError> {
        let state = get_pair_state(&env).ok_or(PairError::NotInitialized)?;
        Ok(state.lp_token)
    }

    /// Returns the current dynamic fee in basis points.
    pub fn get_current_fee_bps(env: Env) -> u32 {
        match get_fee_state(&env) {
            Some(fs) => compute_fee_bps(&fs),
            None => 30,
        }
    }

    /// Returns the fee that will actually be charged on the next swap (issue #350).
    ///
    /// Unlike `get_current_fee_bps()` which returns only the dynamic fee,
    /// this function accounts for factory overrides, matching the fee
    /// the `swap` function will use. Ensures router quotes match execution.
    ///
    /// Returns `(fee_bps, is_override)` where:
    /// - `fee_bps`: The effective fee in basis points that will be applied
    /// - `is_override`: `true` if this is a factory override, `false` for dynamic fee
    ///
    /// When the factory call fails or returns `None` or `Some(0)`, falls back
    /// to the dynamic fee, matching the swap execution logic.
    pub fn get_effective_fee_bps(env: Env) -> Result<(u32, bool), PairError> {
        let state = get_pair_state(&env).ok_or(PairError::NotInitialized)?;
        let fee_state = get_fee_state(&env).ok_or(PairError::NotInitialized)?;

        let dynamic_fee_bps = dynamic_fee::compute_fee_bps(&fee_state);
        let contract_address = env.current_contract_address();

        match FactoryClient::new(&env, &state.factory).try_get_pair_fee_override(&contract_address)
        {
            Ok(Ok(Some(override_bps))) if override_bps > 0 => Ok((override_bps, true)),
            _ => Ok((dynamic_fee_bps, false)),
        }
    }

    /// Returns the fee configuration together with the fee model version so
    /// clients can interpret the values without off-chain config.
    pub fn get_fee_state(env: Env) -> Result<FeeStateView, PairError> {
        let fee_state = get_fee_state(&env).ok_or(PairError::NotInitialized)?;
        Ok(FeeStateView {
            fee_model_version: FEE_MODEL_VERSION,
            current_fee_bps: compute_fee_bps(&fee_state),
            baseline_fee_bps: fee_state.baseline_fee_bps,
            min_fee_bps: fee_state.min_fee_bps,
            max_fee_bps: fee_state.max_fee_bps,
        })
    }

    /// Returns the remaining ledger sequences before this pair's instance
    /// storage expires (issue #214).
    ///
    /// Queries the Soroban host's instance-storage TTL directly, so the value
    /// reflects the actual rent expiry of this contract's state rather than a
    /// cached copy. Returns `0` when instance storage has not been written to
    /// yet (e.g. before `initialize`) or when the host does not report a TTL.
    pub fn get_ttl(env: Env) -> u32 {
        env.storage().instance().ttl().unwrap_or(0)
    }

    /// Returns the cumulative protocol fee collected by this pair as
    /// `(token_a_amount, token_b_amount)`.
    ///
    /// Protocol fees are a share of the existing swap fee and are forwarded to
    /// the factory's `fee_to` at swap time. This view exposes the cumulative
    /// amounts for accounting and acceptance testing.
    pub fn get_protocol_fee_balance(env: Env) -> (i128, i128) {
        let fee_a = env.storage().instance().get(&Symbol::new(&env, "ProtocolFeeA")).unwrap_or(0);
        let fee_b = env.storage().instance().get(&Symbol::new(&env, "ProtocolFeeB")).unwrap_or(0);
        (fee_a, fee_b)
    }

    // ─────────────────────────────────────────
    // Sync
    // ─────────────────────────────────────────

    /// Syncs reserves to actual token balances and updates the oracle timestamp.
    ///
    /// Call after an unsolicited token transfer when the caller wants the
    /// donation recognized as reserves before the next swap.
    pub fn sync(env: Env) -> Result<(), PairError> {
        let _guard = reentrancy::ReentrancyGuard::acquire(&env)?;
        let mut state = get_pair_state(&env).ok_or(PairError::NotInitialized)?;
        let contract = env.current_contract_address();

        let balance_a = TokenClient::new(&env, &state.token_a).balance(&contract);
        let balance_b = TokenClient::new(&env, &state.token_b).balance(&contract);

        state.reserve_a = balance_a;
        state.reserve_b = balance_b;
        state.block_timestamp_last = env.ledger().timestamp();
        state.k_last = balance_a.checked_mul(balance_b).ok_or(PairError::Overflow)?;

        set_pair_state(&env, &state);
        Self::extend_instance_ttl(&env);

        PairEvents::sync(&env, balance_a, balance_b);

        Ok(())
    }

    fn swap_inner(
        env: &Env,
        amount_a_out: i128,
        amount_b_out: i128,
        to: &Address,
    ) -> Result<(), PairError> {
        if amount_a_out <= 0 && amount_b_out <= 0 {
            return Err(PairError::InsufficientOutputAmount);
        }
        let mut pair = get_pair_state(env).ok_or(PairError::NotInitialized)?;
        let mut fee_state = get_fee_state(env).ok_or(PairError::NotInitialized)?;

        if amount_a_out >= pair.reserve_a || amount_b_out >= pair.reserve_b {
            return Err(PairError::InsufficientLiquidity);
        }
        // Reserve floor (issue 393): swaps must leave at least MINIMUM_RESERVE
        // on each side.
        let reserve_a_left = pair.reserve_a.checked_sub(amount_a_out).ok_or(PairError::Overflow)?;
        let reserve_b_left = pair.reserve_b.checked_sub(amount_b_out).ok_or(PairError::Overflow)?;
        if reserve_a_left < coralswap_shared::MINIMUM_RESERVE
            || reserve_b_left < coralswap_shared::MINIMUM_RESERVE
        {
            return Err(PairError::DustAmount);
        }

        // Store pre-swap reserves for price delta calculation
        let reserve_a_before = pair.reserve_a;
        let reserve_b_before = pair.reserve_b;

        dynamic_fee::decay_stale_ema(env, &mut fee_state);
        let dynamic_fee_bps = dynamic_fee::compute_fee_bps(&fee_state);

        // Per-pair fee override (issue #132): if the factory has an override
        // installed for this pair, it takes precedence over the dynamic fee.
        // A failing or missing factory call must NOT revert the swap, so we
        // fall back to the dynamic fee in that case.
        //
        // `Some(0)` is treated as "no override" as well: the factory never
        // persists a zero rate (issue #311), but a legacy value or a hostile
        // factory must not be able to silently zero this pair's swap fee.
        let contract_address = env.current_contract_address();
        let fee_bps = match FactoryClient::new(env, &pair.factory)
            .try_get_pair_fee_override(&contract_address)
        {
            Ok(Ok(Some(override_bps))) if override_bps > 0 => override_bps,
            _ => dynamic_fee_bps,
        };

        if amount_a_out > 0 {
            TokenClient::new(env, &pair.token_a).transfer(&contract_address, to, &amount_a_out);
        }

        if amount_b_out > 0 {
            TokenClient::new(env, &pair.token_b).transfer(&contract_address, to, &amount_b_out);
        }

        // Token transfers made before this call are counted as swap input,
        // including unsolicited donations. Such a donation can relax the
        // fee-adjusted K check only by its own input amount; it does not bypass
        // the invariant. Call sync() first to recognize it as reserves instead.
        let balance_a = TokenClient::new(env, &pair.token_a).balance(&contract_address);

        let balance_b = TokenClient::new(env, &pair.token_b).balance(&contract_address);

        let amount_a_in = (balance_a - (pair.reserve_a - amount_a_out)).max(0);

        let amount_b_in = (balance_b - (pair.reserve_b - amount_b_out)).max(0);

        if amount_a_in <= 0 && amount_b_in <= 0 {
            return Err(PairError::InsufficientInputAmount);
        }

        let fee = fee_bps as i128;

        let balance_a_adj = balance_a
            .checked_mul(math::BPS_DENOMINATOR)
            .ok_or(PairError::Overflow)?
            .checked_sub(amount_a_in * fee)
            .ok_or(PairError::Overflow)?;

        let balance_b_adj = balance_b
            .checked_mul(math::BPS_DENOMINATOR)
            .ok_or(PairError::Overflow)?
            .checked_sub(amount_b_in * fee)
            .ok_or(PairError::Overflow)?;

        let k_before = pair
            .reserve_a
            .checked_mul(pair.reserve_b)
            .ok_or(PairError::Overflow)?
            .checked_mul(100_000_000)
            .ok_or(PairError::Overflow)?;

        let k_after = balance_a_adj.checked_mul(balance_b_adj).ok_or(PairError::Overflow)?;

        if k_after < k_before {
            return Err(PairError::InvalidK);
        }

        // Protocol fee model: the factory's fee_bps is the protocol's share of
        // the swap fee already charged by this pair (not an additional fee).
        // It is expressed in basis points of that fee: 0 = no protocol cut,
        // 10000 = the entire swap fee goes to the protocol.
        let protocol_fee_to = match FactoryClient::new(env, &pair.factory).try_get_fee_to() {
            Ok(Ok(Some(fee_to))) => Some(fee_to),
            _ => None,
        };
        let protocol_fee_bps: u32 = match FactoryClient::new(env, &pair.factory).try_get_fee_bps() {
            Ok(Ok(bps)) => bps.min(10_000),
            _ => 0,
        };

        let protocol_fee_a = if protocol_fee_to.is_some() && protocol_fee_bps > 0 && amount_a_in > 0
        {
            amount_a_in.saturating_mul(fee).saturating_mul(protocol_fee_bps as i128) / 100_000_000
        } else {
            0
        };
        let protocol_fee_b = if protocol_fee_to.is_some() && protocol_fee_bps > 0 && amount_b_in > 0
        {
            amount_b_in.saturating_mul(fee).saturating_mul(protocol_fee_bps as i128) / 100_000_000
        } else {
            0
        };

        if let Some(fee_to) = protocol_fee_to {
            if protocol_fee_a > 0 {
                TokenClient::new(env, &pair.token_a).transfer(
                    &contract_address,
                    &fee_to,
                    &protocol_fee_a,
                );
            }
            if protocol_fee_b > 0 {
                TokenClient::new(env, &pair.token_b).transfer(
                    &contract_address,
                    &fee_to,
                    &protocol_fee_b,
                );
            }

            if protocol_fee_a > 0 || protocol_fee_b > 0 {
                let fee_a_key = Symbol::new(env, "ProtocolFeeA");
                let fee_b_key = Symbol::new(env, "ProtocolFeeB");
                let total_a: i128 = env
                    .storage()
                    .instance()
                    .get(&fee_a_key)
                    .unwrap_or(0i128)
                    .saturating_add(protocol_fee_a);
                let total_b: i128 = env
                    .storage()
                    .instance()
                    .get(&fee_b_key)
                    .unwrap_or(0i128)
                    .saturating_add(protocol_fee_b);
                env.storage().instance().set(&fee_a_key, &total_a);
                env.storage().instance().set(&fee_b_key, &total_b);

                #[allow(deprecated)]
                env.events().publish(
                    (Symbol::new(env, "protocol_fee_collected"),),
                    (fee_to, protocol_fee_a, protocol_fee_b, fee_bps),
                );
            }
        }

        pair.reserve_a = balance_a.checked_sub(protocol_fee_a).ok_or(PairError::Overflow)?;
        pair.reserve_b = balance_b.checked_sub(protocol_fee_b).ok_or(PairError::Overflow)?;
        pair.k_last = pair.reserve_a.checked_mul(pair.reserve_b).ok_or(PairError::Overflow)?;

        pair.block_timestamp_last = env.ledger().timestamp();

        // --- Update volatility tracking after reserves change ---
        // Compute price delta as the absolute change in the price ratio.
        // price_before = reserve_b_before / reserve_a_before (scaled)
        // price_after  = reserve_b / reserve_a (scaled)
        // price_delta  = |price_after - price_before| (scaled)
        const SCALE: i128 = 100_000_000_000_000; // 1e14, matches dynamic_fee::SCALE

        if reserve_a_before > 0 && reserve_b_before > 0 && pair.reserve_a > 0 && pair.reserve_b > 0
        {
            // price_before = (reserve_b_before * SCALE) / reserve_a_before
            let price_before = reserve_b_before
                .checked_mul(SCALE)
                .and_then(|v| v.checked_div(reserve_a_before))
                .unwrap_or(0);

            // price_after = (reserve_b * SCALE) / reserve_a
            let price_after = pair
                .reserve_b
                .checked_mul(SCALE)
                .and_then(|v| v.checked_div(pair.reserve_a))
                .unwrap_or(0);

            // price_delta_abs = |price_after - price_before|
            let price_delta_abs = if price_after > price_before {
                price_after - price_before
            } else {
                price_before - price_after
            };

            // trade_size = total input amount (in terms of reserve A equivalent)
            // For simplicity, use the larger of the two inputs
            let trade_size = amount_a_in.max(amount_b_in);

            // total_reserve = reserve_a + reserve_b (simple sum for size weighting)
            let total_reserve = pair.reserve_a.saturating_add(pair.reserve_b);

            // Update volatility (ignore errors to not break swaps on edge cases)
            let _ = dynamic_fee::update_volatility(
                env,
                &mut fee_state,
                price_delta_abs,
                trade_size,
                total_reserve,
            );
        }

        set_pair_state(env, &pair);
        set_fee_state(env, &fee_state);
        Self::extend_instance_ttl(env);

        PairEvents::swap(
            env,
            to,
            &pair.token_a,
            &pair.token_b,
            amount_a_in,
            amount_b_in,
            amount_a_out,
            amount_b_out,
            fee_bps,
            to,
        );

        Ok(())
    }

    // ─────────────────────────────────────────────────────────────────────────
    // Admin: Configure Dynamic Fee Parameters
    // ─────────────────────────────────────────────────────────────────────────

    /// Sets the EMA staleness decay threshold (in ledgers).
    ///
    /// The dynamic fee engine begins exponential time-based decay of the
    /// volatility accumulator when a pool has been idle (no swaps) for this
    /// many ledgers. This prevents idle pools from perpetually charging
    /// inflated fees based on stale historical volatility.
    ///
    /// # Authorization
    /// This function requires authorization from the factory's admin signers.
    /// The factory is determined at initialization time.
    ///
    /// # Parameters
    /// - `new_threshold`: New staleness threshold in ledgers
    ///   - Minimum: 1 (decay starts after next ledger)
    ///   - Maximum: 100,000 (~11.6 days at 5s/ledger)
    ///   - Typical: 100–1,000 ledgers
    ///
    /// # Validation
    /// Returns `InvalidStaleThreshold` if:
    /// - `new_threshold == 0` (must be at least 1)
    /// - `new_threshold > 100_000` (capped for safety)
    ///
    /// # Event
    /// Emits `stale_threshold_updated` with the new threshold on success.
    ///
    /// # Backward Compatibility
    /// Existing pools remain unaffected until this function is explicitly called.
    /// Default behavior uses `DEFAULT_STALE_LEDGER_THRESHOLD` (100 ledgers).
    pub fn set_stale_threshold(env: Env, new_threshold: u32) -> Result<(), PairError> {
        // Authorize against the factory's admin signers via cross-contract call.
        // We retrieve the factory address from pair state, then delegate auth check
        // to the factory (which implements governance::verify_multisig internally).
        let pair = get_pair_state(&env).ok_or(PairError::NotInitialized)?;
        let mut fee_state = get_fee_state(&env).ok_or(PairError::NotInitialized)?;

        // Require authorization from the factory.
        // The factory contract is responsible for managing its signers and
        // enforcing multisig checks. Here we simply require auth from the factory address.
        pair.factory.require_auth();

        // Validate the new threshold is in the safe range [1, 100_000].
        if new_threshold == 0 || new_threshold > 100_000 {
            return Err(PairError::InvalidStaleThreshold);
        }

        // Update the stale threshold.
        fee_state.stale_threshold = new_threshold;
        set_fee_state(&env, &fee_state);
        Self::extend_instance_ttl(&env);

        // Emit event for off-chain indexing.
        PairEvents::stale_threshold_updated(&env, new_threshold);

        Ok(())
    }

    /// Updates the dynamic-fee parameters of this pair (issue #327).
    ///
    /// Each `Some` field of `update` replaces the stored value; `None` fields
    /// are left alone. The *resulting* parameters are validated as a set, so
    /// several fields can be changed together.
    ///
    /// # Authorization
    /// The pair's factory. Reach it through `Factory::set_pair_fee_params`,
    /// which requires the factory multisig quorum.
    ///
    /// # Validation
    /// - the update must change at least one field
    /// - `min_fee_bps <= baseline_fee_bps <= max_fee_bps <= 10_000`
    /// - `cooldown_divisor >= 1`
    ///
    /// # Effect
    /// Takes effect immediately for the next fee computation; `get_fee_state`
    /// reports the new bounds. The volatility accumulator is not reset, the
    /// fee is clamped to the new bounds on read.
    ///
    /// # Events
    /// One `fee_param` event per parameter that actually changed, carrying the
    /// old and new value.
    ///
    /// # Errors
    /// | Error             | Condition                                      |
    /// |-------------------|------------------------------------------------|
    /// | `NotInitialized`  | Pair storage absent                            |
    /// | `InvalidFeeParams`| empty update, or the resulting set is invalid  |
    pub fn set_fee_params(env: Env, update: FeeParamsUpdate) -> Result<(), PairError> {
        let pair = get_pair_state(&env).ok_or(PairError::NotInitialized)?;
        let mut fee_state = get_fee_state(&env).ok_or(PairError::NotInitialized)?;

        pair.factory.require_auth();

        let old = fee_state.clone();
        if let Some(v) = update.baseline_fee_bps {
            fee_state.baseline_fee_bps = v;
        }
        if let Some(v) = update.min_fee_bps {
            fee_state.min_fee_bps = v;
        }
        if let Some(v) = update.max_fee_bps {
            fee_state.max_fee_bps = v;
        }
        if let Some(v) = update.ramp_up_multiplier {
            fee_state.ramp_up_multiplier = v;
        }
        if let Some(v) = update.cooldown_divisor {
            fee_state.cooldown_divisor = v;
        }

        let changes = [
            (symbol_short!("baseline"), old.baseline_fee_bps, fee_state.baseline_fee_bps),
            (symbol_short!("min"), old.min_fee_bps, fee_state.min_fee_bps),
            (symbol_short!("max"), old.max_fee_bps, fee_state.max_fee_bps),
            (symbol_short!("ramp_up"), old.ramp_up_multiplier, fee_state.ramp_up_multiplier),
            (symbol_short!("cooldown"), old.cooldown_divisor, fee_state.cooldown_divisor),
        ];
        // An update that supplies nothing is almost certainly a caller bug.
        let supplied = update.baseline_fee_bps.is_some()
            || update.min_fee_bps.is_some()
            || update.max_fee_bps.is_some()
            || update.ramp_up_multiplier.is_some()
            || update.cooldown_divisor.is_some();
        if !supplied
            || fee_state.max_fee_bps > MAX_FEE_BPS
            || fee_state.min_fee_bps > fee_state.baseline_fee_bps
            || fee_state.baseline_fee_bps > fee_state.max_fee_bps
            || fee_state.cooldown_divisor == 0
        {
            return Err(PairError::InvalidFeeParams);
        }

        set_fee_state(&env, &fee_state);
        Self::extend_instance_ttl(&env);

        for (name, was, now) in changes {
            if was != now {
                PairEvents::fee_param_updated(&env, name, was, now);
            }
        }

        Ok(())
    }

    /// Pauses or unpauses this pair's LP token (issue #313).
    ///
    /// # Why this entry point exists
    ///
    /// The factory initializes each LP token with the **pair** as its admin, so
    /// the pair is the only address authorized to `mint`, `burn` and `pause`
    /// that token. Nothing on the pair forwarded to `LpToken::pause`, so the
    /// flag was unreachable in production: it could only ever be observed as
    /// `false`. This relays the factory's decision to the token, which is the
    /// only place the flag can be honoured.
    ///
    /// # Authorization
    /// The factory address (same channel as `set_stale_threshold`). Note this is
    /// the pair's own factory-auth gate, not the factory's multisig: callers
    /// should reach it through a factory-governed flow, and the factory is the
    /// address that signs.
    ///
    /// # Effect
    /// While paused, `mint`, `mint_with_one_token`, `burn` and
    /// `burn_single_side` all fail with [`PairError::LpTokenPaused`]. Swaps,
    /// flash loans and LP transfers are unaffected — see `LpToken::pause` for
    /// the exact per-function scope.
    ///
    /// # Errors
    /// | Error              | Condition                                    |
    /// |--------------------|----------------------------------------------|
    /// | `NotInitialized`   | Pair storage absent                           |
    /// | `Unauthorized`     | LP token rejected the call (e.g. wrong admin) |
    /// | `LpTokenUnavailable` | LP token could not be invoked              |
    pub fn set_lp_token_paused(env: Env, paused: bool) -> Result<(), PairError> {
        let pair = get_pair_state(&env).ok_or(PairError::NotInitialized)?;

        pair.factory.require_auth();

        let lp_client = LpTokenClient::new(&env, &pair.lp_token);
        let result = if paused { lp_client.try_pause() } else { lp_client.try_unpause() };

        match result {
            Ok(Ok(())) => {
                // Keep the hot-path hint in step with the token we just paused.
                set_lp_token_paused(&env, paused);
                Ok(())
            }
            Ok(Err(_)) => Err(PairError::LpTokenRejected),
            // A token that cannot even be invoked is a wiring failure, not an
            // authorization one; report it distinctly.
            Err(_) => Err(PairError::LpTokenUnavailable),
        }
    }

    /// Returns `true` when this pair's LP token is paused.
    ///
    /// Fails closed to `false` only in the sense that an unreadable token is
    /// reported as not paused; [`set_lp_token_paused`] is the write path and
    /// [`PairError::LpTokenPaused`] remains the authority on every mint/burn.
    pub fn is_lp_token_paused(env: Env) -> bool {
        let pair = match get_pair_state(&env) {
            Some(p) => p,
            None => return false,
        };
        lp_token_is_paused(&env, &pair.lp_token)
    }

    // ─────────────────────────────────────────
    // Admin: Factory freeze (incident response)
    // ─────────────────────────────────────────

    /// Freezes or unfreezes this pool (issue: pair-level emergency freeze).
    ///
    /// # Why this entry point exists
    ///
    /// Both existing halts need credentials the incident responder may not
    /// hold: the protocol pause is multisig-gated, and the LP-token pause
    /// needs the pair (not the factory) to drive the token. `Factory::freeze_pair`
    /// gives the factory's `fee_to_setter` a single-address, single-transaction
    /// way to stop a compromised pool without pair-level credentials — this is
    /// the pair-side half of that relay.
    ///
    /// # Authorization
    /// The factory address (same channel as `set_stale_threshold` and
    /// `set_lp_token_paused`). The factory is the direct invoker when it calls
    /// through `Factory::freeze_pair`, so invoker-contract authorization
    /// satisfies the guard without an off-chain signature.
    ///
    /// # Effect
    /// While frozen, `swap`, `mint`, `mint_with_one_token`, `burn_single_side`
    /// and `flash_loan` fail with [`PairError::ContractFrozen`]. A proportional
    /// `burn` stays open so LPs can always withdraw, and views, `sync` and
    /// LP-token transfers are unaffected.
    ///
    /// # Errors
    /// | Error              | Condition                       |
    /// |--------------------|---------------------------------|
    /// | `NotInitialized`   | Pair storage absent             |
    pub fn set_frozen(env: Env, frozen: bool) -> Result<(), PairError> {
        let pair = get_pair_state(&env).ok_or(PairError::NotInitialized)?;

        pair.factory.require_auth();

        set_frozen(&env, frozen);
        Self::extend_instance_ttl(&env);

        Ok(())
    }

    /// Returns `true` while this pair is frozen by the factory admin.
    pub fn is_frozen(env: Env) -> bool {
        get_frozen(&env)
    }
}
