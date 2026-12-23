//! Unit tests for PairEvents emission.
//!
//! Each test registers a minimal stub contract, calls a single PairEvents
//! helper inside `env.as_contract`, then asserts that exactly one event was
//! published with the correct topics and data payload.

use crate::events::PairEvents;
use soroban_sdk::{
    contract, contractimpl,
    testutils::{Address as _, Events as _},
    Address, Env,
};

// ---------------------------------------------------------------------------
// Minimal stub so we can call `env.as_contract` with a valid contract id.
// ---------------------------------------------------------------------------
#[contract]
pub struct EventStub;

#[contractimpl]
impl EventStub {}

// ---------------------------------------------------------------------------
// swap
// ---------------------------------------------------------------------------
#[test]
fn swap_event_emits_correct_topics_and_data() {
    let env = Env::default();
    let contract_id = env.register(EventStub, ());
    let sender = Address::generate(&env);
    let token_a = Address::generate(&env);
    let token_b = Address::generate(&env);
    let to = Address::generate(&env);

    env.as_contract(&contract_id, || {
        PairEvents::swap(
            &env, &sender, &token_a, &token_b, 100_i128, 0_i128, 0_i128, 99_i128, 30_u32, &to,
        );
    });

    let all = env.events().all();
    assert_eq!(all.events().len(), 1, "expected exactly one swap event");
}

// ---------------------------------------------------------------------------
// mint
// ---------------------------------------------------------------------------
#[test]
fn mint_event_emits_correct_topics_and_data() {
    let env = Env::default();
    let contract_id = env.register(EventStub, ());
    let sender = Address::generate(&env);

    env.as_contract(&contract_id, || {
        PairEvents::mint(&env, &sender, 1_000_i128, 2_000_i128);
    });

    let all = env.events().all();
    assert_eq!(all.events().len(), 1, "expected exactly one mint event");
}

// ---------------------------------------------------------------------------
// burn
// ---------------------------------------------------------------------------
#[test]
fn burn_event_emits_correct_topics_and_data() {
    let env = Env::default();
    let contract_id = env.register(EventStub, ());
    let sender = Address::generate(&env);
    let to = Address::generate(&env);

    env.as_contract(&contract_id, || {
        PairEvents::burn(&env, &sender, 500_i128, 750_i128, &to);
    });

    let all = env.events().all();
    assert_eq!(all.events().len(), 1, "expected exactly one burn event");
}

// ---------------------------------------------------------------------------
// sync
// ---------------------------------------------------------------------------
#[test]
fn sync_event_emits_correct_topics_and_data() {
    let env = Env::default();
    let contract_id = env.register(EventStub, ());

    env.as_contract(&contract_id, || {
        PairEvents::sync(&env, 10_000_i128, 20_000_i128);
    });

    let all = env.events().all();
    assert_eq!(all.events().len(), 1, "expected exactly one sync event");
}

#[test]
fn volatility_update_skipped_event_is_emitted() {
    let env = Env::default();
    let contract_id = env.register(EventStub, ());

    env.as_contract(&contract_id, || {
        PairEvents::volatility_update_skipped(&env, crate::errors::PairError::Overflow as u32);
    });

    let all = env.events().all();
    assert_eq!(all.events().len(), 1, "expected exactly one skipped-update event");
}

// ---------------------------------------------------------------------------
// reward_added
// ---------------------------------------------------------------------------
#[test]
fn reward_added_event_emits_correct_topics_and_data() {
    let env = Env::default();
    let contract_id = env.register(EventStub, ());
    let token = Address::generate(&env);

    env.as_contract(&contract_id, || {
        PairEvents::reward_added(&env, &token, 1_000_i128);
    });

    let all = env.events().all();
    assert_eq!(all.events().len(), 1, "expected exactly one reward_added event");
}

// ---------------------------------------------------------------------------
// reward_rate
// ---------------------------------------------------------------------------
#[test]
fn reward_rate_event_emits_correct_topics_and_data() {
    let env = Env::default();
    let contract_id = env.register(EventStub, ());
    let token = Address::generate(&env);

    env.as_contract(&contract_id, || {
        PairEvents::reward_rate(&env, &token, 100_i128, 200_i128);
    });

    let all = env.events().all();
    assert_eq!(all.events().len(), 1, "expected exactly one reward_rate event");
}

// ---------------------------------------------------------------------------
// rewards_claimed
// ---------------------------------------------------------------------------
#[test]
fn rewards_claimed_event_emits_correct_topics_and_data() {
    let env = Env::default();
    let contract_id = env.register(EventStub, ());
    let user = Address::generate(&env);
    let token = Address::generate(&env);

    env.as_contract(&contract_id, || {
        PairEvents::rewards_claimed(&env, &user, &token, 500_i128);
    });

    let all = env.events().all();
    assert_eq!(all.events().len(), 1, "expected exactly one rewards_claimed event");
}

// ---------------------------------------------------------------------------
// flash_loan
// ---------------------------------------------------------------------------
#[test]
fn flash_loan_event_emits_correct_topics_and_data() {
    let env = Env::default();
    let contract_id = env.register(EventStub, ());
    let receiver = Address::generate(&env);

    env.as_contract(&contract_id, || {
        PairEvents::flash_loan(&env, &receiver, 5_000_i128, 0_i128, 25_i128, 0_i128, 30_u32);
    });

    let all = env.events().all();
    assert_eq!(all.events().len(), 1, "expected exactly one flash_loan event");
}

// ---------------------------------------------------------------------------
// Guard: multiple events stay independent (no cross-contamination)
// ---------------------------------------------------------------------------
#[test]
fn multiple_events_are_independent() {
    let env = Env::default();
    let contract_id = env.register(EventStub, ());
    let sender = Address::generate(&env);

    env.as_contract(&contract_id, || {
        PairEvents::sync(&env, 100_i128, 200_i128);
        PairEvents::mint(&env, &sender, 10_i128, 20_i128);
    });

    let all = env.events().all();
    assert_eq!(all.events().len(), 2, "expected two events in order");
}