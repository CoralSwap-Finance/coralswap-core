//! Scoped-authorization matrix for the router (issue #487).
//!
//! These tests use explicit `mock_auths` trees (no `mock_all_auths`) so a
//! missing/wrong `require_auth` or changed sub-invocation breaks CI.

#![cfg(test)]

use soroban_sdk::{
    testutils::{Address as _, Ledger as _, MockAuth, MockAuthInvoke},
    token::{StellarAssetClient, TokenClient},
    Address, BytesN, Env, IntoVal, Vec,
};

use crate::RouterClient;

use super::{deploy_router, generate_asset_tokens, setup_pair, MockFactoryClient, MockPairClient};

fn token(env: &Env, id: &Address) -> TokenClient<'_> { TokenClient::new(env, id) }
fn token_admin(env: &Env, id: &Address) -> StellarAssetClient<'_> { StellarAssetClient::new(env, id) }

#[test]
fn swap_exact_in_requires_to_and_input_transfer_auth() {
    let env = Env::default();
    let (router_id, factory_id) = deploy_router(&env);
    let router = RouterClient::new(&env, &router_id);
    let tokens = generate_asset_tokens(&env, 2);
    let t0 = tokens.get(0).unwrap();
    let t1 = tokens.get(1).unwrap();
    setup_pair(&env, &factory_id, &t0, &t1, 1_000_000, 1_000_000);

    let user = Address::generate(&env);
    token_admin(&env, &t0).mock_all_auths().mint(&user, &1_000);
    let deadline = env.ledger().timestamp() + 100;
    let path = Vec::from_array(&env, [t0.clone(), t1.clone()]);

    env.mock_auths(&[
        MockAuth {
            address: &user,
            invoke: &MockAuthInvoke {
                contract: &router_id,
                fn_name: "swap_exact_tokens_for_tokens",
                args: (1_000i128, 0i128, path.clone(), user.clone(), deadline, Option::<u32>::None, Option::<u32>::None).into_val(&env),
                sub_invokes: &[MockAuthInvoke {
                    contract: &t0,
                    fn_name: "transfer",
                    args: (user.clone(), {
                        // pair address is deterministic via factory storage; read it
                        MockFactoryClient::new(&env, &factory_id).get_pair(&t0, &t1).unwrap()
                    }, 1_000i128).into_val(&env),
                    sub_invokes: &[],
                }],
            },
        },
    ]);

    let out = router.swap_exact_tokens_for_tokens(&1_000, &0, &path, &user, &deadline, &None, &None);
    assert!(out.get(0).unwrap() > 0);
    let auths = env.auths();
    assert_eq!(auths.len(), 1);
    assert_eq!(auths[0].0, user);
}

#[test]
#[should_panic]
fn swap_exact_in_rejects_wrong_signer() {
    let env = Env::default();
    let (router_id, factory_id) = deploy_router(&env);
    let router = RouterClient::new(&env, &router_id);
    let tokens = generate_asset_tokens(&env, 2);
    let t0 = tokens.get(0).unwrap();
    let t1 = tokens.get(1).unwrap();
    setup_pair(&env, &factory_id, &t0, &t1, 1_000_000, 1_000_000);
    let user = Address::generate(&env);
    let attacker = Address::generate(&env);
    token_admin(&env, &t0).mock_all_auths().mint(&user, &1_000);
    let deadline = env.ledger().timestamp() + 100;
    let path = Vec::from_array(&env, [t0.clone(), t1.clone()]);

    env.mock_auths(&[MockAuth {
        address: &attacker,
        invoke: &MockAuthInvoke {
            contract: &router_id,
            fn_name: "swap_exact_tokens_for_tokens",
            args: (1_000i128, 0i128, path.clone(), user.clone(), deadline, Option::<u32>::None, Option::<u32>::None).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    router.swap_exact_tokens_for_tokens(&1_000, &0, &path, &user, &deadline, &None, &None);
}

#[test]
#[should_panic]
fn swap_exact_in_rejects_wrong_amount_auth() {
    let env = Env::default();
    let (router_id, factory_id) = deploy_router(&env);
    let router = RouterClient::new(&env, &router_id);
    let tokens = generate_asset_tokens(&env, 2);
    let t0 = tokens.get(0).unwrap();
    let t1 = tokens.get(1).unwrap();
    let pair = setup_pair(&env, &factory_id, &t0, &t1, 1_000_000, 1_000_000);
    let user = Address::generate(&env);
    token_admin(&env, &t0).mock_all_auths().mint(&user, &1_000);
    let deadline = env.ledger().timestamp() + 100;
    let path = Vec::from_array(&env, [t0.clone(), t1.clone()]);

    env.mock_auths(&[MockAuth {
        address: &user,
        invoke: &MockAuthInvoke {
            contract: &router_id,
            fn_name: "swap_exact_tokens_for_tokens",
            args: (1_000i128, 0i128, path.clone(), user.clone(), deadline, Option::<u32>::None, Option::<u32>::None).into_val(&env),
            sub_invokes: &[MockAuthInvoke {
                contract: &t0,
                fn_name: "transfer",
                args: (user.clone(), pair, 999i128).into_val(&env), // wrong amount
                sub_invokes: &[],
            }],
        },
    }]);
    router.swap_exact_tokens_for_tokens(&1_000, &0, &path, &user, &deadline, &None, &None);
}


#[test]
fn commit_swap_requires_sender_auth() {
    let env = Env::default();
    env.ledger().with_mut(|l| l.sequence_number = 10);
    let (router_id, _) = deploy_router(&env);
    let router = RouterClient::new(&env, &router_id);
    let sender = Address::generate(&env);
    let hash = BytesN::from_array(&env, &[7u8; 32]);
    env.mock_auths(&[MockAuth {
        address: &sender,
        invoke: &MockAuthInvoke {
            contract: &router_id,
            fn_name: "commit_swap",
            args: (sender.clone(), hash.clone()).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    router.commit_swap(&sender, &hash);
    assert_eq!(env.auths().len(), 1);
    assert_eq!(env.auths()[0].0, sender);
}

#[test]
#[should_panic]
fn commit_swap_rejects_wrong_signer() {
    let env = Env::default();
    env.ledger().with_mut(|l| l.sequence_number = 10);
    let (router_id, _) = deploy_router(&env);
    let router = RouterClient::new(&env, &router_id);
    let sender = Address::generate(&env);
    let attacker = Address::generate(&env);
    let hash = BytesN::from_array(&env, &[7u8; 32]);
    env.mock_auths(&[MockAuth {
        address: &attacker,
        invoke: &MockAuthInvoke {
            contract: &router_id,
            fn_name: "commit_swap",
            args: (sender.clone(), hash.clone()).into_val(&env),
            sub_invokes: &[],
        },
    }]);
    router.commit_swap(&sender, &hash);
}


#[test]
fn remove_liquidity_requires_to_and_pair_deposit_auth() {
    let env = Env::default();
    let (router_id, factory_id) = deploy_router(&env);
    let router = RouterClient::new(&env, &router_id);
    let tokens = generate_asset_tokens(&env, 2);
    let t0 = tokens.get(0).unwrap();
    let t1 = tokens.get(1).unwrap();
    let pair_id = setup_pair(&env, &factory_id, &t0, &t1, 0, 0);
    let pair = MockPairClient::new(&env, &pair_id);
    pair.set_burn_amounts(&100, &200);
    let user = Address::generate(&env);
    let deadline = env.ledger().timestamp() + 100;

    env.mock_auths(&[MockAuth {
        address: &user,
        invoke: &MockAuthInvoke {
            contract: &router_id,
            fn_name: "remove_liquidity",
            args: (t0.clone(), t1.clone(), 50i128, 0i128, 0i128, user.clone(), deadline, Option::<u32>::None).into_val(&env),
            sub_invokes: &[MockAuthInvoke {
                contract: &pair_id,
                fn_name: "deposit_lp",
                args: (user.clone(), 50i128).into_val(&env),
                sub_invokes: &[],
            }],
        },
    }]);

    let (a, b) = router.remove_liquidity(&t0, &t1, &50, &0, &0, &user, &deadline, &None);
    assert_eq!((a, b), (100, 200));
    assert_eq!(env.auths().len(), 1);
    assert_eq!(env.auths()[0].0, user);
}

#[test]
#[should_panic]
fn remove_liquidity_rejects_wrong_amount_auth() {
    let env = Env::default();
    let (router_id, factory_id) = deploy_router(&env);
    let router = RouterClient::new(&env, &router_id);
    let tokens = generate_asset_tokens(&env, 2);
    let t0 = tokens.get(0).unwrap();
    let t1 = tokens.get(1).unwrap();
    let pair_id = setup_pair(&env, &factory_id, &t0, &t1, 0, 0);
    let pair = MockPairClient::new(&env, &pair_id);
    pair.set_burn_amounts(&100, &200);
    let user = Address::generate(&env);
    let deadline = env.ledger().timestamp() + 100;

    env.mock_auths(&[MockAuth {
        address: &user,
        invoke: &MockAuthInvoke {
            contract: &router_id,
            fn_name: "remove_liquidity",
            args: (t0.clone(), t1.clone(), 50i128, 0i128, 0i128, user.clone(), deadline, Option::<u32>::None).into_val(&env),
            sub_invokes: &[MockAuthInvoke {
                contract: &pair_id,
                fn_name: "deposit_lp",
                args: (user.clone(), 49i128).into_val(&env),
                sub_invokes: &[],
            }],
        },
    }]);

    router.remove_liquidity(&t0, &t1, &50, &0, &0, &user, &deadline, &None);
}
