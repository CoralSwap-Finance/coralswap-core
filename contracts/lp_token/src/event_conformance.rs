use crate::{LpToken, LpTokenClient};
use soroban_sdk::{
    testutils::{Address as _, Events as _},
    token::StellarAssetClient,
    Address, Env, String, Val, Vec,
};

fn latest_event(env: &Env) -> (Vec<Val>, Val) {
    let events = env.events().all().events();
    assert_eq!(events.len(), 1, "each token state change must emit exactly one event");
    let (_, topics, data) = events.get(0).unwrap();
    (topics, data)
}

fn assert_same_event(sac: &(Vec<Val>, Val), lp: &(Vec<Val>, Val)) {
    assert_eq!(lp, sac, "LP token event must match the SAC topics and data");
}

#[test]
fn lp_token_events_match_stellar_asset_contract() {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let holder = Address::generate(&env);
    let spender = Address::generate(&env);
    let recipient = Address::generate(&env);
    let next_admin = Address::generate(&env);

    let sac_id = env.register_stellar_asset_contract_v2(admin.clone()).address();
    let sac = StellarAssetClient::new(&env, &sac_id);
    let lp_id = env.register(LpToken, ());
    let lp = LpTokenClient::new(&env, &lp_id);
    lp.initialize(&admin, &7, &String::from_str(&env, "Test LP"), &String::from_str(&env, "TLP"));

    sac.mint(&holder, &100);
    let sac_event = latest_event(&env);
    lp.mint(&holder, &100);
    assert_same_event(&sac_event, &latest_event(&env));

    let expiration = env.ledger().sequence() + 100;
    sac.approve(&holder, &spender, &60, &expiration);
    let sac_event = latest_event(&env);
    lp.approve(&holder, &spender, &60, &expiration);
    assert_same_event(&sac_event, &latest_event(&env));

    sac.transfer_from(&spender, &holder, &recipient, &15);
    let sac_event = latest_event(&env);
    lp.transfer_from(&spender, &holder, &recipient, &15);
    assert_same_event(&sac_event, &latest_event(&env));

    sac.burn_from(&spender, &holder, &5);
    let sac_event = latest_event(&env);
    lp.burn_from(&spender, &holder, &5);
    assert_same_event(&sac_event, &latest_event(&env));

    sac.burn(&holder, &10);
    let sac_event = latest_event(&env);
    lp.burn(&holder, &10);
    assert_same_event(&sac_event, &latest_event(&env));

    sac.transfer(&holder, &recipient, &0);
    let sac_event = latest_event(&env);
    lp.transfer(&holder, &recipient, &0);
    assert_same_event(&sac_event, &latest_event(&env));

    sac.transfer_from(&spender, &holder, &recipient, &0);
    let sac_event = latest_event(&env);
    lp.transfer_from(&spender, &holder, &recipient, &0);
    assert_same_event(&sac_event, &latest_event(&env));

    sac.approve(&holder, &spender, &0, &expiration);
    let sac_event = latest_event(&env);
    lp.approve(&holder, &spender, &0, &expiration);
    assert_same_event(&sac_event, &latest_event(&env));

    sac.set_admin(&next_admin);
    let sac_event = latest_event(&env);
    lp.set_admin(&next_admin);
    assert_same_event(&sac_event, &latest_event(&env));

    let alias_admin = Address::generate(&env);
    sac.set_admin(&alias_admin);
    let sac_event = latest_event(&env);
    lp.admin_transfer(&alias_admin);
    assert_same_event(&sac_event, &latest_event(&env));

    lp.pause();
    latest_event(&env);
    assert!(lp.is_paused());
    lp.unpause();
    latest_event(&env);
    assert!(!lp.is_paused());
}

#[test]
fn permit_allowance_update_uses_the_sac_approve_event_shape() {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let owner = Address::generate(&env);
    let spender = Address::generate(&env);
    let sac_id = env.register_stellar_asset_contract_v2(admin).address();
    let sac = StellarAssetClient::new(&env, &sac_id);
    let lp_id = env.register(LpToken, ());

    let expiration = env.ledger().sequence() + 100;
    sac.approve(&owner, &spender, &37, &expiration);
    let sac_event = latest_event(&env);

    env.as_contract(&lp_id, || {
        LpToken::set_allowance(&env, &owner, &spender, 37, expiration);
    });
    assert_same_event(&sac_event, &latest_event(&env));
}
