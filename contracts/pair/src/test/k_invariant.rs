#![cfg(test)]

use crate::{errors::PairError, math::k_holds, Pair, PairClient};
use coralswap_lp_token::{LpToken, LpTokenClient};
use coralswap_mock_flash_receiver::MockFlashReceiver;
use num_bigint::BigInt;
use proptest::prelude::*;
use soroban_sdk::{
    testutils::Address as _,
    token::{StellarAssetClient, TokenClient},
    Address, Bytes, Env, String,
};

proptest! {
    #![proptest_config(ProptestConfig { cases: 10_000, ..ProptestConfig::default() })]

    #[test]
    fn k_holds_matches_big_integer_reference(
        balance_a in 0u128..=1_000_000_000_000_000_000_000_000_000_000_000_000u128,
        balance_b in 0u128..=1_000_000_000_000_000_000_000_000_000_000_000_000u128,
        input_a in 0u128..=1_000_000_000_000_000_000_000_000_000_000_000_000u128,
        input_b in 0u128..=1_000_000_000_000_000_000_000_000_000_000_000_000u128,
        reserve_a in 0u128..=1_000_000_000_000_000_000_000_000_000_000_000_000u128,
        reserve_b in 0u128..=1_000_000_000_000_000_000_000_000_000_000_000_000u128,
        fee_bps in 0u32..=10_000,
    ) {
        let scale = BigInt::from(10_000u32);
        let adjusted_a =
            BigInt::from(balance_a) * &scale - BigInt::from(input_a) * fee_bps;
        let adjusted_b =
            BigInt::from(balance_b) * &scale - BigInt::from(input_b) * fee_bps;
        let expected = adjusted_a >= BigInt::from(0)
            && adjusted_b >= BigInt::from(0)
            && adjusted_a * adjusted_b
                >= BigInt::from(reserve_a) * BigInt::from(reserve_b) * &scale * &scale;

        let actual = k_holds(
            balance_a as i128,
            balance_b as i128,
            input_a as i128,
            input_b as i128,
            reserve_a as i128,
            reserve_b as i128,
            fee_bps,
        );
        prop_assert_eq!(actual, Ok(expected));
    }
}

#[test]
fn large_reserve_pair_operations_succeed() {
    // Raw 18-decimal units, plus the reported 2e15 regression case.
    for reserve in [
        2_000_000_000_000_000i128,
        1_000_000_000_000_000_000_000_000i128,
        1_000_000_000_000_000_000_000_000_000i128,
        1_000_000_000_000_000_000_000_000_000_000i128,
    ] {
        exercise_large_reserve_pool(reserve);
    }
}

fn exercise_large_reserve_pool(reserve: i128) {
    let env = Env::default();
    env.mock_all_auths();

    let admin = Address::generate(&env);
    let user = Address::generate(&env);
    let token_a = env.register_stellar_asset_contract(admin.clone());
    let token_b = env.register_stellar_asset_contract(admin.clone());
    let lp = env.register(LpToken, ());
    let pair = env.register(Pair, ());
    let factory = Address::generate(&env);

    LpTokenClient::new(&env, &lp).initialize(
        &admin,
        &7,
        &String::from_str(&env, "Large Pool LP"),
        &String::from_str(&env, "LPL"),
    );
    let pair_client = PairClient::new(&env, &pair);
    pair_client.initialize(&factory, &token_a, &token_b, &lp);

    StellarAssetClient::new(&env, &token_a).mint(&pair, &reserve);
    StellarAssetClient::new(&env, &token_b).mint(&pair, &reserve);
    pair_client.mint(&user);

    let swap_in = reserve / 1_000_000;
    for (input_token, amount_a_out, amount_b_out) in [
        (token_a.clone(), 0, swap_in * 99 / 100),
        (token_b.clone(), swap_in * 99 / 100, 0),
    ] {
        StellarAssetClient::new(&env, &input_token).mint(&user, &swap_in);
        TokenClient::new(&env, &input_token).transfer(&user, &pair, &swap_in);
        pair_client.swap(&amount_a_out, &amount_b_out, &user);
    }

    let lp_client = LpTokenClient::new(&env, &lp);
    let burn_amount = 10_000i128;
    lp_client.transfer(&user, &pair, &burn_amount);
    pair_client.deposit_lp(&user, &burn_amount);
    pair_client.burn(&user);

    pair_client.burn_single_side(&user, &10_000, &token_a, &1);

    StellarAssetClient::new(&env, &token_a).mint(&pair, &1);
    StellarAssetClient::new(&env, &token_b).mint(&pair, &1);
    pair_client.sync();

    let receiver = env.register(MockFlashReceiver, ());
    let loan_amount = 1_000i128;
    let fee = crate::flash_loan::compute_flash_fee(loan_amount, 30).unwrap();
    StellarAssetClient::new(&env, &token_a).mint(&receiver, &fee);
    pair_client.flash_loan(&receiver, &loan_amount, &0, &Bytes::from_slice(&env, b"repay"));
}

#[test]
fn k_holds_rejects_fee_above_one_hundred_percent() {
    assert_eq!(
        k_holds(1, 1, 1, 1, 1, 1, 10_001),
        Err(PairError::InvalidInput)
    );
}

#[test]
fn invariant_math_handles_i128_boundary() {
    assert_eq!(
        k_holds(i128::MAX, i128::MAX, 0, 0, i128::MAX, i128::MAX, 0),
        Ok(true)
    );
    assert_eq!(k_holds(0, 0, 0, 0, i128::MAX, i128::MAX, 0), Ok(false));
    assert_eq!(
        crate::math::initial_liquidity(i128::MAX, i128::MAX),
        Ok(i128::MAX - crate::math::MINIMUM_LIQUIDITY)
    );
}
