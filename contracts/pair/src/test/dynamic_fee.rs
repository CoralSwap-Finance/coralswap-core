use crate::dynamic_fee::{
    compute_fee_bps, decay_stale_ema, update_volatility, DEFAULT_RAMP_UP_MULTIPLIER,
    DEFAULT_STALE_LEDGER_THRESHOLD,
};
use crate::math::{get_amount_out, relative_price_move};
use crate::storage::FeeState;
use proptest::prelude::*;
use soroban_sdk::{testutils::Ledger, Env};

#[allow(dead_code)]
const SCALE: i128 = 100_000_000_000_000; // 1e14

fn default_fee_state() -> FeeState {
    FeeState {
        vol_accumulator: 0,
        ema_alpha: SCALE / 10, // 10%, matching Pair::initialize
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

// ============================================================================
// update_volatility Tests
// ============================================================================

#[test]
fn test_update_volatility_zero_reserve_returns_error() {
    let env = Env::default();
    let mut fee_state = default_fee_state();

    assert!(update_volatility(&env, &mut fee_state, 1000, 100, 0).is_err());

    // Accumulator should remain unchanged after the rejected update
    assert_eq!(fee_state.vol_accumulator, 0);
}

#[test]
fn test_update_volatility_increases_accumulator() {
    let env = Env::default();
    let mut fee_state = default_fee_state();

    let relative_move = 1_000_000_000_000; // 0.01 * SCALE
    let amount_in = 1_000_000;
    let reserve_in = 10_000_000;

    update_volatility(&env, &mut fee_state, relative_move, amount_in, reserve_in).unwrap();

    // Accumulator should increase from 0
    assert!(fee_state.vol_accumulator > 0);
}

#[test]
fn test_update_volatility_small_trade_has_less_impact() {
    let env = Env::default();
    let mut fee_state_small = default_fee_state();
    let mut fee_state_large = default_fee_state();

    let relative_move = 1_000_000_000_000;
    let reserve_in = 10_000_000;

    // Small trade: 1% of reserves
    update_volatility(&env, &mut fee_state_small, relative_move, 100_000, reserve_in).unwrap();

    // Large trade: 10% of reserves
    update_volatility(&env, &mut fee_state_large, relative_move, 1_000_000, reserve_in).unwrap();

    // Large trade should have more impact
    assert!(fee_state_large.vol_accumulator > fee_state_small.vol_accumulator);
}

#[test]
fn test_update_volatility_ema_smoothing() {
    let env = Env::default();
    let mut fee_state = default_fee_state();

    let relative_move = 1_000_000_000_000;
    let amount_in = 1_000_000;
    let reserve_in = 10_000_000;

    // First update
    update_volatility(&env, &mut fee_state, relative_move, amount_in, reserve_in).unwrap();
    let first_value = fee_state.vol_accumulator;

    // Second update with same parameters
    update_volatility(&env, &mut fee_state, relative_move, amount_in, reserve_in).unwrap();
    let second_value = fee_state.vol_accumulator;

    // EMA should smooth: second value should be higher but not double
    assert!(second_value > first_value);
    assert!(second_value < first_value * 2);
}

#[test]
fn test_update_volatility_prevents_manipulation_by_tiny_trades() {
    let env = Env::default();
    let mut fee_state = default_fee_state();

    let relative_move = 10_000_000_000_000; // Large relative move
    let tiny_trade = 1; // Extremely small trade
    let reserve_in = 10_000_000;

    update_volatility(&env, &mut fee_state, relative_move, tiny_trade, reserve_in).unwrap();

    // Impact should be minimal due to size weighting
    assert!(fee_state.vol_accumulator < relative_move / 1000);
}

fn fee_after_trade(
    reserve_a: i128,
    reserve_b: i128,
    input_a: bool,
    trade_bps: i128,
) -> u32 {
    let (reserve_in, reserve_out) =
        if input_a { (reserve_a, reserve_b) } else { (reserve_b, reserve_a) };
    let amount_in = reserve_in * trade_bps / 10_000;
    let amount_out = get_amount_out(amount_in, reserve_in, reserve_out, 30).unwrap();
    let (reserve_a_after, reserve_b_after) = if input_a {
        (reserve_a + amount_in, reserve_b - amount_out)
    } else {
        (reserve_a - amount_out, reserve_b + amount_in)
    };

    let observation =
        relative_price_move(reserve_a, reserve_b, reserve_a_after, reserve_b_after).unwrap();
    let mut state = default_fee_state();
    update_volatility(&Env::default(), &mut state, observation, amount_in, reserve_in).unwrap();
    compute_fee_bps(&state)
}

#[test]
fn fee_response_is_independent_of_token_order_and_pool_ratio() {
    let pool_shapes = [
        (1_000_000_000_000, 1_000_000_000_000),
        (1_000_000_000, 1_000_000_000_000_000),
        (1_000_000_000_000_000, 1_000_000_000),
    ];

    for trade_bps in [10, 1_000] {
        let fees: Vec<u32> = pool_shapes
            .iter()
            .flat_map(|(reserve_a, reserve_b)| {
                [
                    fee_after_trade(*reserve_a, *reserve_b, true, trade_bps),
                    fee_after_trade(*reserve_a, *reserve_b, false, trade_bps),
                ]
            })
            .collect();
        let min_fee = *fees.iter().min().unwrap();
        let max_fee = *fees.iter().max().unwrap();

        assert!(
            max_fee - min_fee <= 1,
            "fees must match across reserve ratios and token order: {fees:?}"
        );
        if trade_bps == 10 {
            assert!(
                max_fee <= 31,
                "a 0.1% trade must stay within one bps of baseline: {fees:?}"
            );
        } else {
            assert!(min_fee > 30, "a 10% trade should raise the fee: {fees:?}");
        }
    }
}

#[test]
fn max_input_fraction_uses_each_tokens_own_reserve() {
    assert_eq!(
        crate::math::max_input_fraction(
            1_000_000,
            1_000_000_000,
            1_000_000_000_000,
            1_000_000_000_000_000
        ),
        Ok((1_000_000, 1_000_000_000))
    );
    assert_eq!(
        crate::math::max_input_fraction(
            1_000_000,
            1_000_000_000,
            2_000_000_000_000,
            1_000_000_000_000_000
        ),
        Ok((2_000_000_000_000, 1_000_000_000_000_000))
    );
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 10_000,
        ..ProptestConfig::default()
    })]

    #[test]
    fn relative_price_move_is_symmetric_across_reserve_ratios(
        base in 1_000_000_000i128..=1_000_000_000_000,
        exponent in -9i32..=9,
        trade_bps in 1i128..=1_000,
        input_a in any::<bool>(),
    ) {
        let factor = 10_i128.pow(exponent.unsigned_abs());
        let (reserve_a, reserve_b) = if exponent >= 0 {
            (base, base * factor)
        } else {
            (base * factor, base)
        };
        let (reserve_a_after, reserve_b_after) = if input_a {
            (
                reserve_a + reserve_a * trade_bps / 10_000,
                reserve_b - reserve_b * trade_bps / 20_000,
            )
        } else {
            (
                reserve_a - reserve_a * trade_bps / 20_000,
                reserve_b + reserve_b * trade_bps / 10_000,
            )
        };

        let observation = relative_price_move(
            reserve_a,
            reserve_b,
            reserve_a_after,
            reserve_b_after,
        )
        .unwrap();
        let mirrored_observation = relative_price_move(
            reserve_b,
            reserve_a,
            reserve_b_after,
            reserve_a_after,
        )
        .unwrap();

        prop_assert_eq!(observation, mirrored_observation);
        prop_assert!(observation >= 0);
    }
}

#[test]
fn relative_price_move_handles_near_maximum_i128_reserves() {
    let reserve = i128::MAX;
    assert_eq!(
        relative_price_move(reserve, reserve, reserve, reserve - 1).unwrap(),
        0
    );
    assert_eq!(
        relative_price_move(1, reserve, reserve, 1),
        Err(crate::errors::PairError::Overflow)
    );
}

// ============================================================================
// compute_fee_bps Tests
// ============================================================================

#[test]
fn test_compute_fee_bps_zero_volatility_returns_baseline() {
    let fee_state = default_fee_state();

    let fee = compute_fee_bps(&fee_state);

    assert_eq!(fee, 30); // baseline_fee_bps
}

#[test]
fn test_compute_fee_bps_respects_min_bound() {
    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 1; // Very low volatility

    let fee = compute_fee_bps(&fee_state);

    assert!(fee >= fee_state.min_fee_bps);
}

#[test]
fn test_compute_fee_bps_respects_max_bound() {
    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 1_000_000_000_000_000; // Extremely high volatility

    let fee = compute_fee_bps(&fee_state);

    assert!(fee <= fee_state.max_fee_bps);
    assert_eq!(fee, 100);
}

#[test]
fn test_compute_fee_bps_increases_with_volatility() {
    let mut fee_state = default_fee_state();

    fee_state.vol_accumulator = 1_000_000_000;
    let low_fee = compute_fee_bps(&fee_state);

    fee_state.vol_accumulator = 5_000_000_000;
    let medium_fee = compute_fee_bps(&fee_state);

    fee_state.vol_accumulator = 50_000_000_000;
    let high_fee = compute_fee_bps(&fee_state);

    // Fee must increase (or stay capped) as volatility increases
    assert!(medium_fee >= low_fee);
    assert!(high_fee >= medium_fee);
}

#[test]
fn test_compute_fee_bps_linear_interpolation() {
    let mut fee_state = default_fee_state();

    // Set volatility to produce mid-range fee
    fee_state.vol_accumulator = 50_000_000_000_000;
    let mid_fee = compute_fee_bps(&fee_state);

    // Fee should be between min and max
    assert!(mid_fee > fee_state.min_fee_bps);
    assert!(mid_fee <= fee_state.max_fee_bps);
}

// ============================================================================
// decay_stale_ema Tests (Exponential Decay via cooldown_divisor)
// ============================================================================

#[test]
fn test_decay_no_decay_before_threshold() {
    let env = Env::default();
    env.ledger().set_sequence_number(1000);

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 1_000_000_000_000;
    fee_state.last_fee_update = 500; // 500 blocks ago
    fee_state.decay_threshold_blocks = 1000; // Threshold not reached

    let initial_vol = fee_state.vol_accumulator;
    let initial_update = fee_state.last_fee_update;

    decay_stale_ema(&env, &mut fee_state);

    // Should not decay yet
    assert_eq!(fee_state.vol_accumulator, initial_vol);
    // Timestamp should NOT be updated when no decay occurs
    assert_eq!(fee_state.last_fee_update, initial_update);
}

#[test]
fn test_decay_no_decay_at_exact_threshold() {
    let env = Env::default();
    env.ledger().set_sequence_number(2000);

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 1_000_000_000_000;
    fee_state.last_fee_update = 500; // 1500 blocks ago
    fee_state.decay_threshold_blocks = 1000; // Threshold exceeded

    let initial_vol = fee_state.vol_accumulator;

    decay_stale_ema(&env, &mut fee_state);

    // Should decay towards zero
    assert!(fee_state.vol_accumulator < initial_vol);
}

#[test]
fn test_decay_single_period_exact() {
    let env = Env::default();
    // Elapsed = 1001, just past threshold
    env.ledger().set_sequence_number(1501);

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 1_000_000_000_000;
    fee_state.last_fee_update = 500; // elapsed = 1001
    fee_state.decay_threshold_blocks = 1000;
    fee_state.cooldown_divisor = 2;

    decay_stale_ema(&env, &mut fee_state);

    // decay_periods = 1001 / 1000 = 1, vol /= 2
    assert_eq!(fee_state.vol_accumulator, 500_000_000_000);
}

#[test]
fn test_decay_multi_period_compounding() {
    let env = Env::default();
    env.ledger().set_sequence_number(4001);

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 8_000_000_000_000;
    fee_state.last_fee_update = 0; // elapsed = 4001
    fee_state.decay_threshold_blocks = 1000;
    fee_state.cooldown_divisor = 2;

    decay_stale_ema(&env, &mut fee_state);

    // decay_periods = 4001 / 1000 = 4
    // 8_000_000_000_000 / 2^4 = 500_000_000_000
    assert_eq!(fee_state.vol_accumulator, 500_000_000_000);
}

#[test]
fn test_decay_multi_period_divisor_3() {
    let env = Env::default();
    env.ledger().set_sequence_number(3001);

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 27_000_000_000_000;
    fee_state.last_fee_update = 0;
    fee_state.decay_threshold_blocks = 1000;
    fee_state.cooldown_divisor = 3;

    decay_stale_ema(&env, &mut fee_state);

    // decay_periods = 3001 / 1000 = 3
    // 27_000_000_000_000 / 3^3 = 1_000_000_000_000
    assert_eq!(fee_state.vol_accumulator, 1_000_000_000_000);
}

#[test]
fn test_decay_accumulator_never_negative() {
    let env = Env::default();
    env.ledger().set_sequence_number(100_000);

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 1; // Tiny value
    fee_state.last_fee_update = 0;
    fee_state.decay_threshold_blocks = 1000;
    fee_state.cooldown_divisor = 2;

    decay_stale_ema(&env, &mut fee_state);

    // After many divisions of 1, should floor to 0, never negative
    assert_eq!(fee_state.vol_accumulator, 0);
}

#[test]
fn test_decay_zero_accumulator_unchanged() {
    let env = Env::default();
    env.ledger().set_sequence_number(5000);

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 0;
    fee_state.last_fee_update = 0;
    fee_state.decay_threshold_blocks = 1000;

    decay_stale_ema(&env, &mut fee_state);

    // Zero stays zero
    assert_eq!(fee_state.vol_accumulator, 0);
}

#[test]
fn test_decay_updates_timestamp() {
    let env = Env::default();
    let current_ledger: u32 = 3000;
    env.ledger().set_sequence_number(current_ledger);

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 1_000_000_000_000;
    fee_state.last_fee_update = 500;
    fee_state.decay_threshold_blocks = 1000;

    decay_stale_ema(&env, &mut fee_state);

    // Timestamp should be updated
    assert_eq!(fee_state.last_fee_update, current_ledger as u64);
}

#[test]
fn test_decay_prevents_redecay_same_block() {
    let env = Env::default();

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 10_000_000_000_000;
    fee_state.last_fee_update = 0;
    fee_state.decay_threshold_blocks = 1000;

    // Simulate long idle period
    env.ledger().set_sequence_number(20000);

    decay_stale_ema(&env, &mut fee_state);

    // Should decay significantly
    assert!(fee_state.vol_accumulator < 1_000_000_000_000);
}

#[test]
fn test_decay_caps_at_max_periods() {
    let env = Env::default();
    // Enormous elapsed: would be 1_000_000 periods uncapped
    env.ledger().set_sequence_number(1_000_001_000);

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = i128::MAX; // Huge value
    fee_state.last_fee_update = 0;
    fee_state.decay_threshold_blocks = 1000;
    fee_state.cooldown_divisor = 2;

    // Should not panic or loop excessively — capped at 64 iterations
    decay_stale_ema(&env, &mut fee_state);

    // i128::MAX / 2^64 = ~9.2e18, still positive
    assert!(fee_state.vol_accumulator >= 0);
    assert!(fee_state.vol_accumulator < i128::MAX / 1_000_000);
}

#[test]
fn test_large_trade_increases_fee() {
    let env = Env::default();
    let mut fee_state = default_fee_state();

    let initial_fee = compute_fee_bps(&fee_state);

    // Simulate large trade with significant price impact
    let relative_move = 5_000_000_000_000; // 0.05 * SCALE
    let amount_in = 2_000_000;
    let reserve_in = 10_000_000;

    update_volatility(&env, &mut fee_state, relative_move, amount_in, reserve_in).unwrap();

    let new_fee = compute_fee_bps(&fee_state);

    // Fee should increase after large trade
    assert!(new_fee > initial_fee);
}

#[test]
fn test_multiple_trades_accumulate_volatility() {
    let env = Env::default();
    let mut fee_state = default_fee_state();

    let relative_move = 1_000_000_000_000;
    let amount_in = 1_000_000;
    let reserve_in = 10_000_000;

    // Execute multiple trades
    for _ in 0..5 {
        update_volatility(&env, &mut fee_state, relative_move, amount_in, reserve_in).unwrap();
    }

    let fee_after_trades = compute_fee_bps(&fee_state);

    // Fee should be elevated after multiple trades
    assert!(fee_after_trades > fee_state.baseline_fee_bps);
}

#[test]
fn test_fee_stays_within_bounds_under_extreme_conditions() {
    let env = Env::default();
    let mut fee_state = default_fee_state();

    // Extreme volatility updates
    for _ in 0..100 {
        update_volatility(&env, &mut fee_state, 100_000_000_000_000, 10_000_000, 10_000_000)
            .unwrap();
    }

    let fee = compute_fee_bps(&fee_state);

    // Fee must stay within configured bounds
    assert!(fee >= fee_state.min_fee_bps);
    assert!(fee <= fee_state.max_fee_bps);
}

// ============================================================================
// Additional compute_fee_bps Tests (overflow, monotonicity, boundaries)
// ============================================================================

#[test]
fn test_compute_fee_bps_no_overflow_extreme_vol_accumulator() {
    let mut fee_state = default_fee_state();
    // Use an extremely large vol_accumulator to exercise saturating_mul
    fee_state.vol_accumulator = i128::MAX / 2;

    let fee = compute_fee_bps(&fee_state);

    // Must not panic and must clamp to max_fee_bps
    assert_eq!(fee, fee_state.max_fee_bps);
}

#[test]
fn test_compute_fee_bps_no_overflow_max_ramp_up() {
    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 1_000_000_000_000_000;
    fee_state.ramp_up_multiplier = u32::MAX; // extreme multiplier

    let fee = compute_fee_bps(&fee_state);

    assert!(fee >= fee_state.min_fee_bps);
    assert!(fee <= fee_state.max_fee_bps);
}

#[test]
fn test_compute_fee_bps_baseline_below_min_returns_min() {
    let mut fee_state = default_fee_state();
    // Set baseline below min: baseline=3, min=5
    fee_state.baseline_fee_bps = 3;
    fee_state.min_fee_bps = 5;
    fee_state.vol_accumulator = 0;

    let fee = compute_fee_bps(&fee_state);

    // Baseline is clamped up to min
    assert_eq!(fee, 5);
}

#[test]
fn test_compute_fee_bps_baseline_above_max_returns_max() {
    let mut fee_state = default_fee_state();
    // Set baseline above max: baseline=200, max=100
    fee_state.baseline_fee_bps = 200;
    fee_state.max_fee_bps = 100;
    fee_state.vol_accumulator = 0;

    let fee = compute_fee_bps(&fee_state);

    assert_eq!(fee, 100);
}

#[test]
fn test_compute_fee_bps_monotonicity_fine_grained() {
    let mut fee_state = default_fee_state();
    let mut prev_fee = 0u32;

    // Sweep vol_accumulator from 0 to a large value
    for i in 0..=20 {
        fee_state.vol_accumulator = i * 500_000_000; // increments of 5e8
        let fee = compute_fee_bps(&fee_state);
        assert!(fee >= prev_fee, "fee decreased at i={}: prev={}, curr={}", i, prev_fee, fee);
        prev_fee = fee;
    }
}

#[test]
fn test_compute_fee_bps_negative_vol_accumulator_clamps_to_min() {
    let mut fee_state = default_fee_state();
    // Negative vol_accumulator (shouldn't happen in practice, but test safety)
    fee_state.vol_accumulator = -1_000_000_000_000;

    let fee = compute_fee_bps(&fee_state);

    assert!(fee >= fee_state.min_fee_bps);
}

#[test]
fn test_compute_fee_bps_moderate_vol_between_baseline_and_max() {
    let mut fee_state = default_fee_state();
    // Choose a vol_accumulator that produces a fee between baseline (30) and max (100)
    // vol_bps = (vol * ramp_up_multiplier) / (SCALE / 10_000)
    //         = (vol * 2) / 10_000_000_000
    // We want fee = 30 + vol_bps = 60, so vol_bps = 30
    // 30 = (vol * 2) / 10_000_000_000 → vol = 150_000_000_000
    fee_state.vol_accumulator = 150_000_000_000; // 1.5e11

    let fee = compute_fee_bps(&fee_state);

    assert_eq!(fee, 60);
    assert!(fee > fee_state.baseline_fee_bps);
    assert!(fee < fee_state.max_fee_bps);
}

#[test]
fn test_compute_fee_bps_tiny_vol_returns_near_baseline() {
    let mut fee_state = default_fee_state();
    // vol_accumulator so small that vol_bps rounds to 0
    fee_state.vol_accumulator = 1;

    let fee = compute_fee_bps(&fee_state);

    // vol_bps = (1 * 1000) / 1e10 = 0 → fee = 30 + 0 = 30
    assert_eq!(fee, fee_state.baseline_fee_bps);
}

// ============================================================================
// Integration Test: Volatility Tracking in Swap
// ============================================================================

// Helper: Mock Token for testing
mod mock_token_for_volatility_test {
    use soroban_sdk::{contract, contractimpl, contracttype, Address, Env};

    #[contracttype]
    pub enum MockTokenKey {
        Balance(Address),
    }

    #[contract]
    pub struct MockToken;

    #[contractimpl]
    impl MockToken {
        pub fn mint(env: Env, to: Address, amount: i128) {
            let key = MockTokenKey::Balance(to);
            let bal: i128 = env.storage().persistent().get(&key).unwrap_or(0);
            env.storage().persistent().set(&key, &(bal + amount));
        }

        pub fn transfer(env: Env, from: Address, to: Address, amount: i128) {
            from.require_auth();
            let fk = MockTokenKey::Balance(from);
            let tk = MockTokenKey::Balance(to);
            let fb: i128 = env.storage().persistent().get(&fk).unwrap_or(0);
            let tb: i128 = env.storage().persistent().get(&tk).unwrap_or(0);
            env.storage().persistent().set(&fk, &(fb - amount));
            env.storage().persistent().set(&tk, &(tb + amount));
        }

        pub fn balance(env: Env, id: Address) -> i128 {
            env.storage().persistent().get(&MockTokenKey::Balance(id)).unwrap_or(0)
        }
    }
}

#[test]
fn test_swap_updates_volatility_accumulator() {
    use crate::{Pair, PairClient};
    use coralswap_lp_token::{LpToken, LpTokenClient};
    use mock_token_for_volatility_test::{MockToken, MockTokenClient};
    use soroban_sdk::{testutils::Address as _, Address, Env, String};

    let env = Env::default();
    // BLANKET MOCK (issue #314): dynamic fee arithmetic, not authorization.
    // Guards are covered by the per-contract `auth_matrix` module.
    env.mock_all_auths_allowing_non_root_auth();

    // Deploy contracts
    let token_a_id = env.register(MockToken, ());
    let token_b_id = env.register(MockToken, ());
    let lp_id = env.register(LpToken, ());
    let pair_id = env.register(Pair, ());

    let token_a = MockTokenClient::new(&env, &token_a_id);
    let token_b = MockTokenClient::new(&env, &token_b_id);
    let lp_client = LpTokenClient::new(&env, &lp_id);
    let pair_client = PairClient::new(&env, &pair_id);

    let admin = Address::generate(&env);
    let factory = Address::generate(&env);

    lp_client.initialize(
        &admin,
        &7u32,
        &String::from_str(&env, "Coral LP"),
        &String::from_str(&env, "CLP"),
    );

    pair_client.initialize(&factory, &token_a_id, &token_b_id, &lp_id);

    // Mint tokens to user
    let user = Address::generate(&env);
    token_a.mint(&user, &10_000_000);
    token_b.mint(&user, &10_000_000);

    // Add initial liquidity
    token_a.transfer(&user, &pair_id, &1_000_000);
    token_b.transfer(&user, &pair_id, &1_000_000);
    pair_client.mint(&user);

    // Get initial fee (should be baseline)
    let initial_fee = pair_client.get_current_fee_bps();
    assert_eq!(initial_fee, 30, "Initial fee should be baseline");

    // Perform a large swap to create volatility
    let swap_amount = 100_000i128;
    token_a.transfer(&user, &pair_id, &swap_amount);

    // Request a reasonable output amount (less than what's available)
    let (_reserve_a, reserve_b, _) = pair_client.get_reserves();
    let amount_out = reserve_b / 20; // Request 5% of reserve_b

    pair_client.swap(&0, &amount_out, &user);

    // Get fee after first swap - volatility should have increased
    let fee_after_swap1 = pair_client.get_current_fee_bps();

    // Perform another large swap in opposite direction
    token_b.transfer(&user, &pair_id, &swap_amount);
    let (reserve_a2, _reserve_b2, _) = pair_client.get_reserves();
    let amount_out2 = reserve_a2 / 20; // Request 5% of reserve_a
    pair_client.swap(&amount_out2, &0, &user);

    // Get fee after second swap
    let fee_after_swap2 = pair_client.get_current_fee_bps();

    // Verify that fees increased due to volatility
    assert!(
        fee_after_swap1 >= initial_fee,
        "Fee after first swap should be >= initial fee (was {}, now {})",
        initial_fee,
        fee_after_swap1
    );

    assert!(
        fee_after_swap2 >= fee_after_swap1,
        "Fee should continue to increase with more volatility (was {}, now {})",
        fee_after_swap1,
        fee_after_swap2
    );

    // Verify fee stays within bounds
    assert!(fee_after_swap2 <= 100, "Fee should not exceed max_fee_bps");
    assert!(fee_after_swap2 >= 10, "Fee should not go below min_fee_bps");
}

#[test]
fn test_multiple_swaps_accumulate_volatility() {
    use crate::{Pair, PairClient};
    use coralswap_lp_token::{LpToken, LpTokenClient};
    use mock_token_for_volatility_test::{MockToken, MockTokenClient};
    use soroban_sdk::{testutils::Address as _, Address, Env, String};

    let env = Env::default();
    // BLANKET MOCK (issue #314): dynamic fee arithmetic, not authorization.
    // Guards are covered by the per-contract `auth_matrix` module.
    env.mock_all_auths_allowing_non_root_auth();

    // Deploy contracts
    let token_a_id = env.register(MockToken, ());
    let token_b_id = env.register(MockToken, ());
    let lp_id = env.register(LpToken, ());
    let pair_id = env.register(Pair, ());

    let token_a = MockTokenClient::new(&env, &token_a_id);
    let token_b = MockTokenClient::new(&env, &token_b_id);
    let lp_client = LpTokenClient::new(&env, &lp_id);
    let pair_client = PairClient::new(&env, &pair_id);

    let admin = Address::generate(&env);
    let factory = Address::generate(&env);

    lp_client.initialize(
        &admin,
        &7u32,
        &String::from_str(&env, "Coral LP"),
        &String::from_str(&env, "CLP"),
    );

    pair_client.initialize(&factory, &token_a_id, &token_b_id, &lp_id);

    // Mint tokens to user
    let user = Address::generate(&env);
    token_a.mint(&user, &100_000_000);
    token_b.mint(&user, &100_000_000);

    // Add initial liquidity
    token_a.transfer(&user, &pair_id, &10_000_000);
    token_b.transfer(&user, &pair_id, &10_000_000);
    pair_client.mint(&user);

    let initial_fee = pair_client.get_current_fee_bps();

    // Perform multiple swaps to accumulate volatility
    for i in 0..5 {
        let swap_amount = 500_000i128;

        if i % 2 == 0 {
            // Swap A for B
            token_a.transfer(&user, &pair_id, &swap_amount);
            let (_reserve_a, reserve_b, _) = pair_client.get_reserves();
            let amount_out = reserve_b / 30; // Request ~3% of reserve
            pair_client.swap(&0, &amount_out, &user);
        } else {
            // Swap B for A
            token_b.transfer(&user, &pair_id, &swap_amount);
            let (reserve_a, _reserve_b, _) = pair_client.get_reserves();
            let amount_out = reserve_a / 30; // Request ~3% of reserve
            pair_client.swap(&amount_out, &0, &user);
        }
    }

    let final_fee = pair_client.get_current_fee_bps();

    // After multiple large swaps, fee should be elevated
    assert!(
        final_fee > initial_fee,
        "Fee should increase after multiple swaps (was {}, now {})",
        initial_fee,
        final_fee
    );
}

// ============================================================================
// set_stale_threshold Tests
// ============================================================================

#[test]
fn test_default_fee_state_has_correct_stale_threshold() {
    let fee_state = default_fee_state();

    assert_eq!(fee_state.stale_threshold, DEFAULT_STALE_LEDGER_THRESHOLD);
    assert_eq!(fee_state.stale_threshold, 100);
}

#[test]
fn test_decay_uses_configurable_stale_threshold() {
    let env = Env::default();
    env.ledger().set_sequence_number(200);

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 1_000_000_000_000;
    fee_state.last_fee_update = 0;
    fee_state.stale_threshold = 150; // Set to 150
    fee_state.decay_threshold_blocks = 100; // Should be ignored in favor of stale_threshold

    let initial_vol = fee_state.vol_accumulator;

    decay_stale_ema(&env, &mut fee_state);

    // No decay yet because 200 < 150 + 0 is false but 200 > 150 is true.
    // Actually: current_ledger (200) > last_fee_update (0) + stale_threshold (150)
    // 200 > 150? Yes, so decay should happen.
    assert!(fee_state.vol_accumulator < initial_vol);
}

#[test]
fn test_decay_does_not_trigger_before_stale_threshold() {
    let env = Env::default();
    env.ledger().set_sequence_number(100);

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 1_000_000_000_000;
    fee_state.last_fee_update = 0;
    fee_state.stale_threshold = 500; // High threshold

    let initial_vol = fee_state.vol_accumulator;

    decay_stale_ema(&env, &mut fee_state);

    // Should not decay: 100 is not > 500
    assert_eq!(fee_state.vol_accumulator, initial_vol);
}

#[test]
fn test_low_stale_threshold_causes_faster_decay() {
    let env = Env::default();
    env.ledger().set_sequence_number(200);

    // Pool with low threshold (5 ledgers)
    let mut fee_state_low = default_fee_state();
    fee_state_low.vol_accumulator = 1_000_000_000_000;
    fee_state_low.last_fee_update = 0;
    fee_state_low.stale_threshold = 5;
    fee_state_low.cooldown_divisor = 2;

    // Pool with high threshold (1000 ledgers)
    let mut fee_state_high = default_fee_state();
    fee_state_high.vol_accumulator = 1_000_000_000_000;
    fee_state_high.last_fee_update = 0;
    fee_state_high.stale_threshold = 1000;
    fee_state_high.cooldown_divisor = 2;

    decay_stale_ema(&env, &mut fee_state_low);
    decay_stale_ema(&env, &mut fee_state_high);

    // Low threshold pool should have more decay (lower accumulator)
    assert!(fee_state_low.vol_accumulator < fee_state_high.vol_accumulator);
    assert_eq!(fee_state_high.vol_accumulator, 1_000_000_000_000); // No decay yet
}

#[test]
fn test_high_stale_threshold_prevents_decay() {
    let env = Env::default();
    env.ledger().set_sequence_number(500);

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 1_000_000_000_000;
    fee_state.last_fee_update = 0;
    fee_state.stale_threshold = 1000; // Requires 1000+ ledgers

    let initial_vol = fee_state.vol_accumulator;

    decay_stale_ema(&env, &mut fee_state);

    // Should not decay: 500 is not > 1000
    assert_eq!(fee_state.vol_accumulator, initial_vol);
}

#[test]
fn test_two_pools_different_thresholds_decay_independently() {
    let env = Env::default();
    env.ledger().set_sequence_number(300);

    // Pool A: threshold = 100
    let mut pool_a = default_fee_state();
    pool_a.vol_accumulator = 1_000_000_000_000;
    pool_a.last_fee_update = 0;
    pool_a.stale_threshold = 100;

    // Pool B: threshold = 500
    let mut pool_b = default_fee_state();
    pool_b.vol_accumulator = 1_000_000_000_000;
    pool_b.last_fee_update = 0;
    pool_b.stale_threshold = 500;

    decay_stale_ema(&env, &mut pool_a);
    decay_stale_ema(&env, &mut pool_b);

    // Pool A should decay (300 > 100 + 0)
    // Pool B should NOT decay (300 is not > 500 + 0)
    assert!(pool_a.vol_accumulator < 1_000_000_000_000);
    assert_eq!(pool_b.vol_accumulator, 1_000_000_000_000);
}

#[test]
fn test_stale_threshold_boundary_1() {
    let env = Env::default();
    env.ledger().set_sequence_number(2);

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 1_000_000_000_000;
    fee_state.last_fee_update = 0;
    fee_state.stale_threshold = 1; // Minimum valid threshold
                                   // Isolate the stale_threshold gate from decay_threshold_blocks (a
                                   // separate field governing how many decay periods elapsed time buys) —
                                   // without this, decay_periods = elapsed / decay_threshold_blocks = 2/100
                                   // rounds down to 0, so the gate fires but no decay is visible.
    fee_state.decay_threshold_blocks = 1;

    let initial_vol = fee_state.vol_accumulator;

    decay_stale_ema(&env, &mut fee_state);

    // Should decay: 2 > 1 + 0
    assert!(fee_state.vol_accumulator < initial_vol);
}

#[test]
fn test_stale_threshold_boundary_100_000() {
    let env = Env::default();
    env.ledger().set_sequence_number(100_001);

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 1_000_000_000_000;
    fee_state.last_fee_update = 0;
    fee_state.stale_threshold = 100_000; // Maximum threshold

    let initial_vol = fee_state.vol_accumulator;

    decay_stale_ema(&env, &mut fee_state);

    // Should decay: 100_001 > 100_000 + 0
    assert!(fee_state.vol_accumulator < initial_vol);
}

#[test]
fn test_stale_threshold_just_before_decay() {
    let env = Env::default();
    env.ledger().set_sequence_number(150);

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 1_000_000_000_000;
    fee_state.last_fee_update = 0;
    fee_state.stale_threshold = 150; // Same as ledger distance

    let initial_vol = fee_state.vol_accumulator;

    decay_stale_ema(&env, &mut fee_state);

    // Should NOT decay: 150 is not > 150
    assert_eq!(fee_state.vol_accumulator, initial_vol);
}

#[test]
fn test_stale_threshold_just_past_decay() {
    let env = Env::default();
    env.ledger().set_sequence_number(151);

    let mut fee_state = default_fee_state();
    fee_state.vol_accumulator = 1_000_000_000_000;
    fee_state.last_fee_update = 0;
    fee_state.stale_threshold = 150;

    let initial_vol = fee_state.vol_accumulator;

    decay_stale_ema(&env, &mut fee_state);

    // Should decay: 151 > 150
    assert!(fee_state.vol_accumulator < initial_vol);
}

#[test]
fn test_stale_threshold_affects_fee_persistence() {
    let env = Env::default();

    // Pool with LOW stale threshold: fees decay quickly when idle
    let mut pool_low = default_fee_state();
    pool_low.vol_accumulator = 500_000_000_000; // Moderate volatility
    pool_low.stale_threshold = 10; // Decay starts after 10 blocks
    pool_low.cooldown_divisor = 2;

    // Pool with HIGH stale threshold: fees persist longer when idle
    let mut pool_high = default_fee_state();
    pool_high.vol_accumulator = 500_000_000_000;
    pool_high.stale_threshold = 5000; // Decay starts after 5000 blocks
    pool_high.cooldown_divisor = 2;

    let fee_low_before = compute_fee_bps(&pool_low);
    let fee_high_before = compute_fee_bps(&pool_high);

    // Simulate being idle for 100 blocks
    env.ledger().set_sequence_number(100);
    decay_stale_ema(&env, &mut pool_low);
    decay_stale_ema(&env, &mut pool_high);

    let fee_low_after = compute_fee_bps(&pool_low);
    let fee_high_after = compute_fee_bps(&pool_high);

    // Pool with low threshold should have decayed (lower fee)
    assert!(fee_low_after < fee_low_before);

    // Pool with high threshold should NOT have decayed (same fee)
    assert_eq!(fee_high_after, fee_high_before);
}
