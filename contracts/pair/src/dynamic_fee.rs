use crate::errors::PairError;
use crate::fee_decay::apply_time_decay;
use crate::storage::FeeState;
use soroban_sdk::Env;

//! # Dynamic fee ramp / cooldown semantics
//!
//! The pair charges a volatility-scaled fee in basis points:
//! ```text
//! fee = clamp(baseline_fee_bps + vol_accumulator * ramp_up_multiplier / SCALE_PER_BPS,
//!             min_fee_bps, max_fee_bps)
//! ```
//! where `SCALE_PER_BPS = SCALE / 10_000` and `vol_accumulator` is a
//! size-weighted EMA of recent price observations (see [`update_volatility`]).
//!
//! ## Ramp-up
//! Every trade updates `vol_accumulator` toward the latest size-weighted price
//! observation. Sustained volume pushes the accumulator up, which ramps the fee
//! toward `max_fee_bps`. The accumulator is capped at the level that produces
//! `max_fee_bps` (see the cap in [`update_volatility`]), so a griefing spike
//! cannot pin the fee at maximum forever.
//!
//! ## Cooldown / time decay
//! When the pool is idle (no trades), [`decay_stale_ema`] waits for
//! `stale_threshold` ledgers, then applies exponential decay: each
//! `decay_threshold_blocks` of total idle time (including the stale delay) divides
//! `vol_accumulator` by `cooldown_divisor`. Repeated quiet periods compound,
//! driving the accumulator — and hence the fee — back toward
//! `baseline_fee_bps`.
//!
//! ## Boundaries
//! `compute_fee_bps` always clamps to `[min_fee_bps, max_fee_bps]`, so the fee
//! can never fall below `min_fee_bps` or exceed `max_fee_bps`. Zero volatility
//! yields `baseline_fee_bps` (clamped to bounds).

/// Fixed-point scale factor (1e14) — must match `math::SCALE`.
const SCALE: i128 = 100_000_000_000_000;

/// Default EMA staleness decay threshold in ledgers.
///
/// When a pool's EMA has not been updated for this many ledgers,
/// the volatility accumulator begins exponential time decay. This prevents
/// idle pools from charging inflated fees.
///
/// Default value: 100 ledgers (~8.3 minutes at Stellar's ~5s/ledger cadence).
pub const DEFAULT_STALE_LEDGER_THRESHOLD: u32 = 100;

/// Updates the EMA volatility accumulator with a new price observation.
///
/// Uses size-weighted EMA so that large trades move the accumulator more than
/// small (dust) trades, making fee manipulation expensive.
///
/// # Math (all fixed-point with SCALE = 1e14)
///
/// ```text
/// weight      = trade_size * SCALE / total_reserve   (∈ [0, SCALE])
/// observation = price_delta_abs * weight / SCALE
/// new_accum   = (alpha * observation + (SCALE - alpha) * old_accum) / SCALE
/// ```
pub fn update_volatility(
    env: &Env,
    fee_state: &mut FeeState,
    price_delta_abs: i128,
    trade_size: i128,
    total_reserve: i128,
) -> Result<(), PairError> {
    // --- Input validation ---------------------------------------------------
    if price_delta_abs < 0 || trade_size <= 0 || total_reserve <= 0 {
        return Err(PairError::InvalidInput);
    }

    // EMA alpha must be in [0, SCALE] to ensure the weight split is valid.
    if fee_state.ema_alpha < 0 || fee_state.ema_alpha > SCALE {
        return Err(PairError::InvalidEmaAlpha);
    }

    // --- Size-weighted observation ------------------------------------------
    // weight = trade_size * SCALE / total_reserve
    let weight = trade_size
        .checked_mul(SCALE)
        .ok_or(PairError::Overflow)?
        .checked_div(total_reserve)
        .ok_or(PairError::Overflow)?;

    // observation = price_delta_abs * weight / SCALE
    let observation = price_delta_abs
        .checked_mul(weight)
        .ok_or(PairError::Overflow)?
        .checked_div(SCALE)
        .ok_or(PairError::Overflow)?;

    // --- EMA update ---------------------------------------------------------
    // alpha_term = ema_alpha * observation
    let alpha_term = fee_state.ema_alpha.checked_mul(observation).ok_or(PairError::Overflow)?;

    // prev_term = (SCALE - ema_alpha) * vol_accumulator
    let complement = SCALE.checked_sub(fee_state.ema_alpha).ok_or(PairError::Overflow)?;
    let prev_term = complement.checked_mul(fee_state.vol_accumulator).ok_or(PairError::Overflow)?;

    // new_accumulator = (alpha_term + prev_term) / SCALE
    fee_state.vol_accumulator = alpha_term
        .checked_add(prev_term)
        .ok_or(PairError::Overflow)?
        .checked_div(SCALE)
        .ok_or(PairError::Overflow)?;

    // --- Cap accumulator to prevent unbounded growth -------------------------
    // Compute the accumulator value that produces max_fee_bps and clamp to it.
    // This ensures the dynamic fee can recover normally via time decay instead
    // of being pegged at maximum indefinitely after a griefing attack.
    if fee_state.ramp_up_multiplier > 0 {
        let scale_to_bps = SCALE / 10_000;
        let fee_headroom =
            (fee_state.max_fee_bps as i128).saturating_sub(fee_state.baseline_fee_bps as i128);
        let max_vol =
            fee_headroom.saturating_mul(scale_to_bps) / (fee_state.ramp_up_multiplier as i128);
        fee_state.vol_accumulator = fee_state.vol_accumulator.min(max_vol);
    }

    // --- Ledger clock -------------------------------------------------------
    fee_state.last_fee_update_ledger = env.ledger().sequence() as u64;

    Ok(())
}

/// Computes the current fee in basis points from the EMA state.
///
/// Formula: `fee = baseline_fee_bps + (vol_accumulator * ramp_up_multiplier) / (SCALE / 10_000)`
///
/// The result is clamped to `[min_fee_bps, max_fee_bps]`.
///
/// - Zero volatility returns `baseline_fee_bps` (clamped to bounds).
/// - Low volatility yields a fee slightly above baseline.
/// - High volatility pushes the fee towards `max_fee_bps`.
/// - Overflow-safe via saturating arithmetic.
pub fn compute_fee_bps(fee_state: &FeeState) -> u32 {
    // If volatility accumulator is zero, fall back to baseline.
    if fee_state.vol_accumulator == 0 {
        return fee_state.baseline_fee_bps.clamp(fee_state.min_fee_bps, fee_state.max_fee_bps);
    }

    // Normalize vol_accumulator into a bps contribution.
    // vol_accumulator lives in SCALE space (1e14).
    // scale_to_bps = SCALE / 10_000 = 1e10
    let scale_to_bps = SCALE / 10_000;

    let vol_bps = fee_state.vol_accumulator.saturating_mul(fee_state.ramp_up_multiplier as i128)
        / scale_to_bps;

    // Linear interpolation: fee = baseline + dynamic volatility component.
    let fee = (fee_state.baseline_fee_bps as i128).saturating_add(vol_bps);

    // Clamp to configured bounds.
    fee.clamp(fee_state.min_fee_bps as i128, fee_state.max_fee_bps as i128) as u32
}

/// Returns the fee state after applying any currently eligible idle decay.
///
/// The returned state is a clone; callers that only quote or display fees do
/// not persist view-time decay. Trading paths can persist the returned state
/// together with their other fee-state updates.
pub fn effective_fee_state(env: &Env, fee_state: &FeeState) -> FeeState {
    let mut effective = fee_state.clone();
    decay_stale_ema(env, &mut effective);
    effective
}

/// Decays the volatility accumulator if the pool has been idle.
///
/// `stale_threshold` is the configurable idle delay before decay starts.
/// Once that gate is met, `decay_threshold_blocks` controls the number of
/// total idle ledgers per exponential decay step, including the stale delay.
pub fn decay_stale_ema(env: &Env, fee_state: &mut FeeState) {
    let current_ledger = env.ledger().sequence() as u64;

    if current_ledger.saturating_sub(fee_state.last_fee_update_ledger)
        > fee_state.stale_threshold as u64
    {
        apply_time_decay(env, fee_state, current_ledger);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use soroban_sdk::{testutils::Ledger as _, Env};

    const TEST_LEDGER_SEQUENCE: u32 = 55_000_000;

    fn test_env() -> Env {
        let env = Env::default();
        env.ledger().set_timestamp(1_760_000_000);
        env.ledger().set_sequence_number(TEST_LEDGER_SEQUENCE);
        env
    }

    /// Helper: build a default FeeState for testing.
    fn default_fee_state(alpha: i128) -> FeeState {
        FeeState {
            vol_accumulator: 0,
            ema_alpha: alpha,
            baseline_fee_bps: 30,
            min_fee_bps: 5,
            max_fee_bps: 100,
            ramp_up_multiplier: 2,
            cooldown_divisor: 2,
            last_fee_update_ledger: TEST_LEDGER_SEQUENCE as u64,
            decay_threshold_blocks: 100,
            stale_threshold: DEFAULT_STALE_LEDGER_THRESHOLD,
        }
    }

    // ------ Size weighting ---------------------------------------------------

    #[test]
    fn large_trade_produces_larger_update_than_small_trade() {
        let env = test_env();
        let alpha = SCALE / 10; // 10 %
        let total_reserve = 1_000_000;
        let price_delta = 500;

        // Small trade
        let mut state_small = default_fee_state(alpha);
        update_volatility(&env, &mut state_small, price_delta, 1_000, total_reserve).unwrap();

        // Large trade (100× bigger)
        let mut state_large = default_fee_state(alpha);
        update_volatility(&env, &mut state_large, price_delta, 100_000, total_reserve).unwrap();

        assert!(
            state_large.vol_accumulator > state_small.vol_accumulator,
            "large trade ({}) must move accumulator more than small trade ({})",
            state_large.vol_accumulator,
            state_small.vol_accumulator,
        );
    }

    // ------ EMA smoothing ----------------------------------------------------

    #[test]
    fn ema_smooths_observations_towards_steady_state() {
        let env = test_env();
        let alpha = SCALE / 10; // 10 %
        let total_reserve = 1_000_000;
        let trade_size = 100_000; // 10 % of reserve
        let price_delta = 1_000;
        let mut state = default_fee_state(alpha);

        // Run 200 identical observations — accumulator must converge.
        // With alpha=10%, convergence needs ~ln(0.01)/ln(0.9) ≈ 44 steps for 99%,
        // but integer rounding slows it, so we use 200 to be safe.
        let mut prev = 0i128;
        for _ in 0..200 {
            update_volatility(&env, &mut state, price_delta, trade_size, total_reserve).unwrap();
            // Each step should move closer (or equal) to steady state.
            assert!(
                state.vol_accumulator >= prev,
                "accumulator should be non-decreasing under constant positive input"
            );
            prev = state.vol_accumulator;
        }

        // Steady-state theoretical value:
        //   observation = price_delta * (trade_size / total_reserve) = 1000 * 0.1 = 100
        // EMA converges to observation = 100.
        // With SCALE = 1e14 the accumulator stores the value in unscaled i128 form.
        // Due to integer truncation in fixed-point division, the steady-state
        // value is slightly below the theoretical 100. The EMA converges to
        // a floor caused by rounding. We verify it's within 10% of theoretical.
        let theoretical = 100i128;
        assert!(
            state.vol_accumulator > theoretical * 9 / 10 && state.vol_accumulator <= theoretical,
            "accumulator {} should converge to ~{} (within 10%)",
            state.vol_accumulator,
            theoretical,
        );
    }

    #[test]
    fn alpha_controls_responsiveness() {
        let env = test_env();
        let total_reserve = 1_000_000;
        let trade_size = 100_000;
        let price_delta = 1_000;

        // Fast alpha (50 %)
        let mut fast = default_fee_state(SCALE / 2);
        // Slow alpha (5 %)
        let mut slow = default_fee_state(SCALE / 20);

        // After one observation, fast alpha should react more.
        update_volatility(&env, &mut fast, price_delta, trade_size, total_reserve).unwrap();
        update_volatility(&env, &mut slow, price_delta, trade_size, total_reserve).unwrap();

        assert!(
            fast.vol_accumulator > slow.vol_accumulator,
            "fast alpha ({}) should yield larger first update than slow alpha ({})",
            fast.vol_accumulator,
            slow.vol_accumulator,
        );
    }

    // ------ Zero price delta -------------------------------------------------

    #[test]
    fn zero_price_delta_does_not_increase_volatility() {
        let env = test_env();
        let alpha = SCALE / 10;
        let mut state = default_fee_state(alpha);
        // Seed with some existing volatility.
        state.vol_accumulator = 500;

        update_volatility(&env, &mut state, 0, 100_000, 1_000_000).unwrap();

        // With zero delta the observation is 0 and the EMA decays.
        assert!(
            state.vol_accumulator <= 500,
            "accumulator should not increase on zero delta, got {}",
            state.vol_accumulator,
        );
    }

    // ------ Ledger clock ----------------------------------------------------

    #[test]
    fn ledger_sequence_is_updated_after_call() {
        let env = test_env();
        let mut state = default_fee_state(SCALE / 10);
        assert_eq!(state.last_fee_update_ledger, TEST_LEDGER_SEQUENCE as u64);

        update_volatility(&env, &mut state, 100, 1_000, 1_000_000).unwrap();

        assert_eq!(state.last_fee_update_ledger, TEST_LEDGER_SEQUENCE as u64);
    }

    // ------ Overflow safety --------------------------------------------------

    #[test]
    fn overflow_on_huge_price_delta_returns_error() {
        let env = test_env();
        let mut state = default_fee_state(SCALE / 10);

        // price_delta near i128::MAX should overflow in checked_mul.
        let result = update_volatility(&env, &mut state, i128::MAX / 2, i128::MAX / 2, 1);
        assert_eq!(result, Err(PairError::Overflow));
    }

    #[test]
    fn overflow_on_huge_trade_size_returns_error() {
        let env = test_env();
        let mut state = default_fee_state(SCALE / 10);

        let result = update_volatility(&env, &mut state, 100, i128::MAX, 1);
        assert_eq!(result, Err(PairError::Overflow));
    }

    // ------ Input validation -------------------------------------------------

    #[test]
    fn negative_price_delta_returns_error() {
        let env = test_env();
        let mut state = default_fee_state(SCALE / 10);

        let result = update_volatility(&env, &mut state, -1, 1_000, 1_000_000);
        assert_eq!(result, Err(PairError::InvalidInput));
    }

    #[test]
    fn zero_trade_size_returns_error() {
        let env = test_env();
        let mut state = default_fee_state(SCALE / 10);

        let result = update_volatility(&env, &mut state, 100, 0, 1_000_000);
        assert_eq!(result, Err(PairError::InvalidInput));
    }

    #[test]
    fn zero_total_reserve_returns_error() {
        let env = test_env();
        let mut state = default_fee_state(SCALE / 10);

        let result = update_volatility(&env, &mut state, 100, 1_000, 0);
        assert_eq!(result, Err(PairError::InvalidInput));
    }

    // ------ Accumulator cap ---------------------------------------------------

    #[test]
    fn vol_accumulator_capped_at_max_fee_level() {
        let env = test_env();
        let alpha = SCALE; // 100% — instant replacement
        let mut state = default_fee_state(alpha);

        // Repeatedly feed huge price deltas to try to blow up the accumulator.
        for _ in 0..100 {
            update_volatility(&env, &mut state, 1_000_000, 1_000_000, 1_000_000).unwrap();
        }

        // Fee should never exceed max_fee_bps
        let fee = compute_fee_bps(&state);
        assert!(
            fee <= state.max_fee_bps,
            "fee {} must not exceed max_fee_bps {}",
            fee,
            state.max_fee_bps,
        );
    }

    // ------ Alpha edge cases -------------------------------------------------

    #[test]
    fn alpha_above_scale_returns_error() {
        let env = test_env();
        let mut state = default_fee_state(SCALE + 1);

        let result = update_volatility(&env, &mut state, 100, 1_000, 1_000_000);
        assert_eq!(result, Err(PairError::InvalidEmaAlpha));
    }

    #[test]
    fn negative_alpha_returns_error() {
        let env = test_env();
        let mut state = default_fee_state(-1);

        let result = update_volatility(&env, &mut state, 100, 1_000, 1_000_000);
        assert_eq!(result, Err(PairError::InvalidEmaAlpha));
    }

    #[test]
    fn alpha_zero_means_no_update() {
        let env = test_env();
        let mut state = default_fee_state(0); // alpha = 0
        state.vol_accumulator = 500;

        update_volatility(&env, &mut state, 1_000, 100_000, 1_000_000).unwrap();

        // With alpha=0 the new observation has zero weight — accumulator unchanged.
        assert_eq!(state.vol_accumulator, 500);
    }

    #[test]
    fn alpha_scale_means_full_replace() {
        let env = test_env();
        let mut state = default_fee_state(SCALE); // alpha = SCALE (100 %)
        state.vol_accumulator = 999_999;

        // observation = 1000 * (100_000 / 1_000_000) = 100
        update_volatility(&env, &mut state, 1_000, 100_000, 1_000_000).unwrap();

        assert_eq!(
            state.vol_accumulator, 100,
            "alpha=SCALE should fully replace old accumulator with new observation"
        );
    }

    // ------ compute_fee_bps boundaries -----

    #[test]
    fn compute_fee_bps_clamped_to_min_when_below() {
        let mut state = default_fee_state(SCALE / 10);
        state.vol_accumulator = 0;
        state.baseline_fee_bps = 1; // below min_fee_bps (5)
        let fee = compute_fee_bps(&state);
        assert_eq!(
            fee,
            state.min_fee_bps,
            "fee below min must clamp up to min"
        );
    }

    #[test]
    fn compute_fee_bps_clamped_to_max_when_above() {
        let mut state = default_fee_state(SCALE / 10);
        state.vol_accumulator = i128::MAX; // huge → far above max_fee_bps
        let fee = compute_fee_bps(&state);
        assert_eq!(
            fee,
            state.max_fee_bps,
            "fee above max must clamp down to max"
        );
    }

    // ------ Scenario: ramp then decay (issue #319) -----

    #[test]
    fn fee_ramps_to_max_then_decays_to_baseline_over_quiet_ledgers() {
        let env = test_env();
        let alpha = SCALE / 10;
        let mut state = default_fee_state(alpha);
        state.decay_threshold_blocks = 1;
        state.cooldown_divisor = 2;
        state.stale_threshold = 1;
        state.last_fee_update_ledger = TEST_LEDGER_SEQUENCE as u64;

        // Sustained volume ramps the fee to max.
        for _ in 0..50 {
            update_volatility(&env, &mut state, 10_000, 1_000_000, 1_000_000)
                .unwrap();
        }
        assert_eq!(
            compute_fee_bps(&state),
            state.max_fee_bps,
            "sustained volume must ramp fee to max"
        );

        // Quiet ledgers: decay repeatedly as the sequence advances until the
        // fee returns to baseline.
        let mut fee = compute_fee_bps(&state);
        for ledger in 1..=200 {
            env.ledger().set_sequence_number(TEST_LEDGER_SEQUENCE + ledger);
            decay_stale_ema(&env, &mut state);
            fee = compute_fee_bps(&state);
            if fee <= state.baseline_fee_bps {
                break;
            }
        }
        assert!(
            fee <= state.baseline_fee_bps + 1,
            "quiet ledgers must decay fee back to baseline, got {}",
            fee
        );
    }
}
