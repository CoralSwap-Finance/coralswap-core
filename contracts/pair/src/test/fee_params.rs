//! Governance setters for the dynamic-fee parameters (issue #327).
//!
//! `Pair::set_fee_params` takes a [`FeeParamsUpdate`] whose `None` fields are
//! left alone. These tests pin each parameter on its own, the atomic
//! multi-field path, every rejection, the events, and that `get_fee_state`
//! reflects a change immediately. The authorization of the entry point is in
//! `auth_matrix`; the factory's multisig wiring is in the factory's tests.

use crate::errors::PairError;
use crate::storage::get_fee_state;
use crate::{Pair, PairClient};
use coralswap_lp_token::{LpToken, LpTokenClient};
use coralswap_shared::FeeParamsUpdate;
use soroban_sdk::testutils::Events;
use soroban_sdk::{testutils::Address as _, Address, Env, String};

fn setup_pair(env: &Env) -> (PairClient<'static>, Address) {
    // BLANKET MOCK (issue #314): these tests are about the values and their
    // validation, not about who may call. Authorization is covered by the
    // scoped `auth_matrix` tests.
    env.mock_all_auths_allowing_non_root_auth();

    let token_a = env.register(Pair, ());
    let token_b = env.register(Pair, ());
    let lp_id = env.register(LpToken, ());
    let pair_id = env.register(Pair, ());

    let admin = Address::generate(env);
    let factory = Address::generate(env);
    LpTokenClient::new(env, &lp_id).initialize(
        &admin,
        &7u32,
        &String::from_str(env, "Coral LP"),
        &String::from_str(env, "CLP"),
    );
    let pair = PairClient::new(env, &pair_id);
    pair.initialize(&factory, &token_a, &token_b, &lp_id);
    (pair, pair_id)
}

fn none() -> FeeParamsUpdate {
    FeeParamsUpdate {
        baseline_fee_bps: None,
        min_fee_bps: None,
        max_fee_bps: None,
        ramp_up_multiplier: None,
        cooldown_divisor: None,
    }
}

/// Reads the stored fee state, including the two fields the view omits.
fn stored(env: &Env, pair_id: &Address) -> crate::storage::FeeState {
    env.as_contract(pair_id, || get_fee_state(env).expect("fee state"))
}

// Defaults set by `initialize`: baseline 30, min 10, max 100, ramp 2, cooldown 2.

#[test]
fn each_parameter_can_be_changed_on_its_own() {
    let env = Env::default();
    let (pair, id) = setup_pair(&env);

    pair.set_fee_params(&FeeParamsUpdate { baseline_fee_bps: Some(40), ..none() });
    let s = stored(&env, &id);
    assert_eq!((s.baseline_fee_bps, s.min_fee_bps, s.max_fee_bps), (40, 10, 100));

    pair.set_fee_params(&FeeParamsUpdate { min_fee_bps: Some(5), ..none() });
    let s = stored(&env, &id);
    assert_eq!((s.baseline_fee_bps, s.min_fee_bps, s.max_fee_bps), (40, 5, 100));

    pair.set_fee_params(&FeeParamsUpdate { max_fee_bps: Some(200), ..none() });
    let s = stored(&env, &id);
    assert_eq!((s.baseline_fee_bps, s.min_fee_bps, s.max_fee_bps), (40, 5, 200));

    pair.set_fee_params(&FeeParamsUpdate { ramp_up_multiplier: Some(7), ..none() });
    let s = stored(&env, &id);
    assert_eq!((s.ramp_up_multiplier, s.cooldown_divisor), (7, 2));

    pair.set_fee_params(&FeeParamsUpdate { cooldown_divisor: Some(4), ..none() });
    let s = stored(&env, &id);
    assert_eq!((s.ramp_up_multiplier, s.cooldown_divisor), (7, 4));
    // The bounds set earlier are untouched by the later single-field updates.
    assert_eq!((s.baseline_fee_bps, s.min_fee_bps, s.max_fee_bps), (40, 5, 200));
}

#[test]
fn view_reflects_a_change_immediately() {
    let env = Env::default();
    let (pair, _) = setup_pair(&env);
    assert_eq!(pair.get_fee_state().baseline_fee_bps, 30);
    assert_eq!(pair.get_current_fee_bps(), 30);

    pair.set_fee_params(&FeeParamsUpdate {
        baseline_fee_bps: Some(55),
        min_fee_bps: Some(20),
        max_fee_bps: Some(300),
        ..none()
    });

    let view = pair.get_fee_state();
    assert_eq!(view.baseline_fee_bps, 55);
    assert_eq!(view.min_fee_bps, 20);
    assert_eq!(view.max_fee_bps, 300);
    // With no volatility the fee is the baseline, so the next fee read moves too.
    assert_eq!(view.current_fee_bps, 55);
    assert_eq!(pair.get_current_fee_bps(), 55);
}

#[test]
fn the_resulting_set_is_validated_so_bounds_can_move_together() {
    let env = Env::default();
    let (pair, id) = setup_pair(&env);

    // Raising `min` alone above the old baseline (30) is inconsistent ...
    assert_eq!(
        pair.try_set_fee_params(&FeeParamsUpdate { min_fee_bps: Some(120), ..none() }),
        Err(Ok(PairError::InvalidFeeParams))
    );
    // ... but the same move is valid when baseline and max move with it.
    pair.set_fee_params(&FeeParamsUpdate {
        min_fee_bps: Some(120),
        baseline_fee_bps: Some(150),
        max_fee_bps: Some(200),
        ..none()
    });
    let s = stored(&env, &id);
    assert_eq!((s.min_fee_bps, s.baseline_fee_bps, s.max_fee_bps), (120, 150, 200));
}

#[test]
fn invalid_values_revert_and_leave_state_untouched() {
    let env = Env::default();
    let (pair, id) = setup_pair(&env);
    let before = stored(&env, &id);

    let cases: [(&str, FeeParamsUpdate); 8] = [
        ("empty update", none()),
        ("min above baseline", FeeParamsUpdate { min_fee_bps: Some(31), ..none() }),
        ("baseline below min", FeeParamsUpdate { baseline_fee_bps: Some(9), ..none() }),
        ("baseline above max", FeeParamsUpdate { baseline_fee_bps: Some(101), ..none() }),
        ("max below baseline", FeeParamsUpdate { max_fee_bps: Some(29), ..none() }),
        ("max above 100%", FeeParamsUpdate { max_fee_bps: Some(10_001), ..none() }),
        ("zero cooldown", FeeParamsUpdate { cooldown_divisor: Some(0), ..none() }),
        (
            "valid field next to an invalid one",
            FeeParamsUpdate { baseline_fee_bps: Some(40), cooldown_divisor: Some(0), ..none() },
        ),
    ];
    for (name, update) in cases {
        assert_eq!(
            pair.try_set_fee_params(&update),
            Err(Ok(PairError::InvalidFeeParams)),
            "{name} must be rejected"
        );
        let after = stored(&env, &id);
        assert_eq!(
            (after.baseline_fee_bps, after.min_fee_bps, after.max_fee_bps),
            (before.baseline_fee_bps, before.min_fee_bps, before.max_fee_bps),
            "{name}: state must be untouched"
        );
        assert_eq!(after.cooldown_divisor, before.cooldown_divisor, "{name}");
    }
}

#[test]
fn limits_are_inclusive() {
    let env = Env::default();
    let (pair, id) = setup_pair(&env);

    // 0 <= min == baseline == max <= 10_000 is the widest legal degenerate set.
    pair.set_fee_params(&FeeParamsUpdate {
        min_fee_bps: Some(0),
        baseline_fee_bps: Some(0),
        max_fee_bps: Some(10_000),
        ..none()
    });
    pair.set_fee_params(&FeeParamsUpdate {
        min_fee_bps: Some(10_000),
        baseline_fee_bps: Some(10_000),
        ..none()
    });
    let s = stored(&env, &id);
    assert_eq!((s.min_fee_bps, s.baseline_fee_bps, s.max_fee_bps), (10_000, 10_000, 10_000));
    // The smallest legal cooldown divisor.
    pair.set_fee_params(&FeeParamsUpdate { cooldown_divisor: Some(1), ..none() });
    assert_eq!(stored(&env, &id).cooldown_divisor, 1);
}

#[test]
fn one_event_is_emitted_per_parameter_that_changed() {
    let env = Env::default();
    let (pair, _) = setup_pair(&env);

    pair.set_fee_params(&FeeParamsUpdate {
        baseline_fee_bps: Some(40),
        max_fee_bps: Some(150),
        ..none()
    });
    assert_eq!(env.events().all().events().len(), 2, "baseline and max changed");

    // Supplying a value equal to the stored one changes nothing: no event.
    pair.set_fee_params(&FeeParamsUpdate {
        baseline_fee_bps: Some(40),
        cooldown_divisor: Some(3),
        ..none()
    });
    assert_eq!(env.events().all().events().len(), 1, "only the cooldown changed");
}

#[test]
fn the_new_bounds_clamp_the_live_fee() {
    let env = Env::default();
    let (pair, _) = setup_pair(&env);

    // A floor above the current baseline forces the fee up to the floor.
    pair.set_fee_params(&FeeParamsUpdate {
        min_fee_bps: Some(60),
        baseline_fee_bps: Some(60),
        max_fee_bps: Some(60),
        ..none()
    });
    assert_eq!(pair.get_current_fee_bps(), 60);
}

#[test]
fn an_uninitialized_pair_reports_not_initialized() {
    let env = Env::default();
    env.mock_all_auths_allowing_non_root_auth();
    let pair = PairClient::new(&env, &env.register(Pair, ()));
    assert_eq!(
        pair.try_set_fee_params(&FeeParamsUpdate { baseline_fee_bps: Some(40), ..none() }),
        Err(Ok(PairError::NotInitialized))
    );
}
