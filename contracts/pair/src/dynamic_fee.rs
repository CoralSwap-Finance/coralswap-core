use crate::errors::PairError;
use crate::fee_decay::apply_time_decay;
use crate::math;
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
//! size-weighted EMA of relative price moves (see [`update_volatility`]).
//!
//! ## Ramp-up
//! Each observation is `relative_price_move * amount_in / reserve_in`. For the
//! default 10% EMA alpha and multiplier 1, the first fee increase is
//! approximately `1_000 * relative_price_move * input_fraction` basis points,
//! before integer rounding and the configured fee cap. The accumulator is
//! capped at the level that produces `max_fee_bps`, so a griefing spike cannot
//! pin the fee at maximum forever.
//!
//! ## Cooldown / time decay
//! When the pool is idle (no trades), [`decay_stale_ema`] applies exponential
//! decay: each `decay_threshold_blocks` of quiet ledgers divides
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

/// Calibrated fee multiplier for relative moves weighted by input/reserve.
///
/// With the default 10% EMA alpha, this maps an initial observation to about
/// `1_000 * relative_price_move * input_fraction` basis points.
pub const DEFAULT_RAMP_UP_MULTIPLIER: u32 = 1;

/// Updates the EMA volatility accumulator with a relative price observation.
///
/// Uses size-weighted EMA so that large trades move the accumulator more than
/// small (dust) trades, making fee manipulation expensive.
///
/// # Math (all fixed-point with SCALE = 1e14)
///
/// ```text
/// price                 = reserve_b / reserve_a
/// relative_price_move   = |price_after - price_before|
///                         / min(price_after, price_before) * SCALE
/// weight                = amount_in * SCALE / reserve_in
/// observation           = relative_price_move * weight / SCALE
/// new_accum             = (alpha * observation + (SCALE - alpha) * old_accum) / SCALE
/// ```
///
/// `relative_price_move` and `weight` are dimensionless values scaled by
/// `SCALE`. The symmetric denominator makes the observation identical when
/// token order is inverted. `amount_in` and `reserve_in` use the same token.
/// The accumulator is capped at
/// `(max_fee_bps - baseline_fee_bps) * (SCALE / 10_000) / ramp_up_multiplier`.
pub fn update_volatility(
    env: &Env,
    fee_state: &mut FeeState,
    relative_price_move: i128,
    amount_in: i128,
    reserve_in: i128,
) -> Result<(), PairError> {
    // --- Input validation ---------------------------------------------------
    if relative_price_move < 0 || amount_in <= 0 || reserve_in <= 0 {
        return Err(PairError::InvalidInput);
    }

    // EMA alpha must be in [0, SCALE] to ensure the weight split is valid.
    if fee_state.ema_alpha < 0 || fee_state.ema_alpha > SCALE {
        return Err(PairError::InvalidEmaAlpha);
    }

    // --- Relative, input-token-weighted observation ------------------------
    let weight = math::mul_div(amount_in, SCALE, reserve_in).ok_or(PairError::Overflow)?;
    let observation =
        math::mul_div(relative_price_move, weight, SCALE).ok_or(PairError::Overflow)?;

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
    // In relative-move units, this is the accumulator value that produces
    // max_fee_bps under compute_fee_bps.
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

    // --- Timestamp ----------------------------------------------------------
    fee_state.last_fee_update = env.ledger().timestamp();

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

/// Decays the volatility accumulator if the pool has been idle.
///
/// Uses the configurable `stale_threshold` field to determine when
/// the pool should begin time-based decay. The threshold can be updated
/// via `Pair::set_stale_threshold()` (factory-admin-gated).
pub fn decay_stale_ema(env: &Env, fee_state: &mut FeeState) {
    let current_ledger = env.ledger().sequence() as u64;

    if current_ledger > fee_state.last_fee_update + (fee_state.stale_threshold as u64) {
        apply_time_decay(env, fee_state, current_ledger);
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------
#[cfg(test)]
mod tests {
    use super::*;
    use soroban_sdk::Env;

    /// Helper: build a default FeeState for testing.
    fn default_fee_state(alpha: i128) -> FeeState {
        FeeState {
            vol_accumulator: 0,
            ema_alpha: alpha,
            baseline_fee_bps: 30,
            min_fee_bps: 5,
            max_fee_bps: 100,
            ramp_up_multiplier: DEFAULT_RAMP_UP_MULTIPLIER,
            cooldown_divisor: 2,
            last_fee_update: 0,
            decay_threshold_blocks: 100,
            stale_threshold: DEFAULT_STALE_LEDGER_THRESHOLD,
        }
    }

    // ------ Input-reserve weighting -----------------------------------------

    #[test]
    fn large_trade_produces_larger_update_than_small_trade() {
        let env = Env::default();
        let alpha = SCALE / 10; // 10 %
        let reserve_in = 1_000_000;
        let relative_move = 500;

        // Small trade
        let mut state_small = default_fee_state(alpha);
        update_volatility(&env, &mut state_small, relative_move, 1_000, reserve_in).unwrap();

        // Large trade (100× bigger)
        let mut state_large = default_fee_state(alpha);
        update_volatility(&env, &mut state_large, relative_move, 100_000, reserve_in).unwrap();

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
        let env = Env::default();
        let alpha = SCALE / 10; // 10 %
        let reserve_in = 1_000_000;
        let amount_in = 100_000; // 10 % of input reserve
        let relative_move = 1_000;
        let mut state = default_fee_state(alpha);

        // Run 200 identical observations — accumulator must converge.
        // With alpha=10%, convergence needs ~ln(0.01)/ln(0.9) ≈ 44 steps for 99%,
        // but integer rounding slows it, so we use 200 to be safe.
        let mut prev = 0i128;
        for _ in 0..200 {
            update_volatility(&env, &mut state, relative_move, amount_in, reserve_in).unwrap();
            // Each step should move closer (or equal) to steady state.
            assert!(
                state.vol_accumulator >= prev,
                "accumulator should be non-decreasing under constant positive input"
            );
            prev = state.vol_accumulator;
        }

        // Steady-state theoretical value:
        //   observation = relative_move * (amount_in / reserve_in) = 1000 * 0.1 = 100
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
        let env = Env::default();
        let reserve_in = 1_000_000;
        let amount_in = 100_000;
        let relative_move = 1_000;

        // Fast alpha (50 %)
        let mut fast = default_fee_state(SCALE / 2);
        // Slow alpha (5 %)
        let mut slow = default_fee_state(SCALE / 20);

        // After one observation, fast alpha should react more.
        update_volatility(&env, &mut fast, relative_move, amount_in, reserve_in).unwrap();
        update_volatility(&env, &mut slow, relative_move, amount_in, reserve_in).unwrap();

        assert!(
            fast.vol_accumulator > slow.vol_accumulator,
            "fast alpha ({}) should yield larger first update than slow alpha ({})",
            fast.vol_accumulator,
            slow.vol_accumulator,
        );
    }

    // ------ Zero relative move ----------------------------------------------

    #[test]
    fn zero_relative_move_does_not_increase_volatility() {
        let env = Env::default();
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

    // ------ Timestamp --------------------------------------------------------

    #[test]
    fn timestamp_is_updated_after_call() {
        let env = Env::default();
        let mut state = default_fee_state(SCALE / 10);
        assert_eq!(state.last_fee_update, 0);

        update_volatility(&env, &mut state, 100, 1_000, 1_000_000).unwrap();

        // Soroban default test env ledger timestamp is 0, but the field must
        // equal whatever the ledger reports.
        assert_eq!(state.last_fee_update, env.ledger().timestamp());
    }

    // ------ Overflow safety --------------------------------------------------

    #[test]
    fn overflow_on_huge_relative_move_returns_error() {
        let env = Env::default();
        let mut state = default_fee_state(SCALE / 10);

        // The huge fixed-point relative move should exceed the accumulator's range.
        let result = update_volatility(&env, &mut state, i128::MAX / 2, 1, 1);
        assert_eq!(result, Err(PairError::Overflow));
    }

    #[test]
    fn overflow_on_huge_input_amount_returns_error() {
        let env = Env::default();
        let mut state = default_fee_state(SCALE / 10);

        let result = update_volatility(&env, &mut state, 100, i128::MAX, 1);
        assert_eq!(result, Err(PairError::Overflow));
    }

    // ------ Input validation -------------------------------------------------

    #[test]
    fn negative_relative_move_returns_error() {
        let env = Env::default();
        let mut state = default_fee_state(SCALE / 10);

        let result = update_volatility(&env, &mut state, -1, 1_000, 1_000_000);
        assert_eq!(result, Err(PairError::InvalidInput));
    }

    #[test]
    fn zero_input_amount_returns_error() {
        let env = Env::default();
        let mut state = default_fee_state(SCALE / 10);

        let result = update_volatility(&env, &mut state, 100, 0, 1_000_000);
        assert_eq!(result, Err(PairError::InvalidInput));
    }

    #[test]
    fn zero_input_reserve_returns_error() {
        let env = Env::default();
        let mut state = default_fee_state(SCALE / 10);

        let result = update_volatility(&env, &mut state, 100, 1_000, 0);
        assert_eq!(result, Err(PairError::InvalidInput));
    }

    // ------ Accumulator cap ---------------------------------------------------

    #[test]
    fn vol_accumulator_capped_at_max_fee_level() {
        let env = Env::default();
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
        let env = Env::default();
        let mut state = default_fee_state(SCALE + 1);

        let result = update_volatility(&env, &mut state, 100, 1_000, 1_000_000);
        assert_eq!(result, Err(PairError::InvalidEmaAlpha));
    }

    #[test]
    fn negative_alpha_returns_error() {
        let env = Env::default();
        let mut state = default_fee_state(-1);

        let result = update_volatility(&env, &mut state, 100, 1_000, 1_000_000);
        assert_eq!(result, Err(PairError::InvalidEmaAlpha));
    }

    #[test]
    fn alpha_zero_means_no_update() {
        let env = Env::default();
        let mut state = default_fee_state(0); // alpha = 0
        state.vol_accumulator = 500;

        update_volatility(&env, &mut state, 1_000, 100_000, 1_000_000).unwrap();

        // With alpha=0 the new observation has zero weight — accumulator unchanged.
        assert_eq!(state.vol_accumulator, 500);
    }

    #[test]
    fn alpha_scale_means_full_replace() {
        let env = Env::default();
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
        let env = Env::default();
        let alpha = SCALE / 10;
        let mut state = default_fee_state(alpha);
        state.decay_threshold_blocks = 1;
        state.cooldown_divisor = 2;
        state.stale_threshold = 1;
        state.last_fee_update = 0;

        // Sustained volume ramps the fee to max (timestamp stays 0).
        for _ in 0..50 {
            update_volatility(&env, &mut state, 10_000_000_000_000, 1_000_000, 1_000_000)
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
            decay_stale_ema(&env, &mut state, ledger);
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
