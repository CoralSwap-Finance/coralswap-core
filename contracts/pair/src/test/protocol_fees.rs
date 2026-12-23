use coralswap_lp_token::{LpToken, LpTokenClient};
use coralswap_mock_flash_receiver::MockFlashReceiver;
use proptest::prelude::*;
use soroban_sdk::{
    contract, contractimpl, contracttype, testutils::Address as _, Address, Bytes, Env, String,
};

use crate::{
    math,
    storage::{get_protocol_fee_state, ProtocolFeeState},
    Pair, PairClient,
};

const INITIAL_RESERVE: i128 = 1_000_000;
const PROTOCOL_FEE_BPS: u32 = 5_000;

#[contracttype]
enum FactoryKey {
    FeeTo,
    FeeBps,
}

#[contract]
pub struct ProtocolFeeFactory;

#[contractimpl]
impl ProtocolFeeFactory {
    pub fn configure(env: Env, fee_to: Address, fee_bps: u32) {
        env.storage().instance().set(&FactoryKey::FeeTo, &fee_to);
        env.storage().instance().set(&FactoryKey::FeeBps, &fee_bps);
    }

    pub fn get_pair_fee_override(_env: Env, _pair: Address) -> Option<u32> {
        None
    }

    pub fn get_fee_to(env: Env) -> Option<Address> {
        env.storage().instance().get(&FactoryKey::FeeTo)
    }

    pub fn get_fee_bps(env: Env) -> u32 {
        env.storage().instance().get(&FactoryKey::FeeBps).unwrap_or(0)
    }

    pub fn is_pair(_env: Env, _pair: Address) -> bool {
        false
    }

    pub fn is_lp_token(_env: Env, _token: Address) -> bool {
        false
    }
}

#[contracttype]
enum TokenKey {
    Balance(Address),
    FailTo,
}

#[contract]
pub struct ProtocolFeeToken;

#[contractimpl]
impl ProtocolFeeToken {
    pub fn mint(env: Env, to: Address, amount: i128) {
        let key = TokenKey::Balance(to);
        let balance: i128 = env.storage().persistent().get(&key).unwrap_or(0);
        env.storage()
            .persistent()
            .set(&key, &balance.checked_add(amount).expect("mock token balance overflow"));
    }

    pub fn set_fail_to(env: Env, destination: Address) {
        env.storage().instance().set(&TokenKey::FailTo, &destination);
    }

    pub fn clear_fail_to(env: Env) {
        env.storage().instance().remove(&TokenKey::FailTo);
    }

    pub fn transfer(env: Env, from: Address, to: Address, amount: i128) {
        from.require_auth();
        let fail_to: Option<Address> = env.storage().instance().get(&TokenKey::FailTo);
        if fail_to.as_ref() == Some(&to) {
            panic!("mock token rejects fee recipient");
        }

        let from_key = TokenKey::Balance(from);
        let to_key = TokenKey::Balance(to);
        let from_balance: i128 = env.storage().persistent().get(&from_key).unwrap_or(0);
        let to_balance: i128 = env.storage().persistent().get(&to_key).unwrap_or(0);
        let new_from = from_balance.checked_sub(amount).expect("mock token underflow");
        let new_to = to_balance.checked_add(amount).expect("mock token overflow");
        env.storage().persistent().set(&from_key, &new_from);
        env.storage().persistent().set(&to_key, &new_to);
    }

    pub fn balance(env: Env, id: Address) -> i128 {
        env.storage().persistent().get(&TokenKey::Balance(id)).unwrap_or(0)
    }
}

struct Setup {
    env: Env,
    pair: PairClient<'static>,
    token_a: ProtocolFeeTokenClient<'static>,
    token_b: ProtocolFeeTokenClient<'static>,
    fee_to: Address,
}

impl Setup {
    fn new() -> Self {
        let env = Env::default();
        env.mock_all_auths_allowing_non_root_auth();

        let fee_to = Address::generate(&env);
        let factory_id = env.register(ProtocolFeeFactory, ());
        ProtocolFeeFactoryClient::new(&env, &factory_id).configure(&fee_to, &PROTOCOL_FEE_BPS);

        let token_a_id = env.register(ProtocolFeeToken, ());
        let token_b_id = env.register(ProtocolFeeToken, ());
        let lp_id = env.register(LpToken, ());
        let pair_id = env.register(Pair, ());

        let token_a = ProtocolFeeTokenClient::new(&env, &token_a_id);
        let token_b = ProtocolFeeTokenClient::new(&env, &token_b_id);
        let lp = LpTokenClient::new(&env, &lp_id);
        lp.initialize(
            &Address::generate(&env),
            &7,
            &String::from_str(&env, "Coral LP"),
            &String::from_str(&env, "CLP"),
        );

        let pair = PairClient::new(&env, &pair_id);
        pair.initialize(&factory_id, &token_a_id, &token_b_id, &lp_id);

        Self { env, pair, token_a, token_b, fee_to }
    }

    fn fund_pool(&self) {
        self.token_a.mint(&self.pair.address, &INITIAL_RESERVE);
        self.token_b.mint(&self.pair.address, &INITIAL_RESERVE);
        self.pair.mint(&Address::generate(&self.env));
    }

    fn assert_balances_match_reserves_and_accrual(&self) {
        let (reserve_a, reserve_b, _) = self.pair.get_reserves();
        let fees = self.protocol_fees();
        assert_eq!(self.token_a.balance(&self.pair.address), reserve_a + fees.fee_a);
        assert_eq!(self.token_b.balance(&self.pair.address), reserve_b + fees.fee_b);
    }

    fn protocol_fees(&self) -> ProtocolFeeState {
        self.env.as_contract(&self.pair.address, || get_protocol_fee_state(&self.env))
    }
}

#[test]
fn swap_accrues_when_fee_recipient_transfer_fails_and_collection_can_retry() {
    let setup = Setup::new();
    setup.fund_pool();
    setup.token_a.set_fail_to(&setup.fee_to);

    let trader = Address::generate(&setup.env);
    let recipient = Address::generate(&setup.env);
    let amount_in = 10_000_i128;
    let amount_out = math::get_amount_out(
        amount_in,
        INITIAL_RESERVE,
        INITIAL_RESERVE,
        setup.pair.get_current_fee_bps(),
    )
    .unwrap();
    setup.token_a.mint(&trader, &amount_in);
    setup.token_a.transfer(&trader, &setup.pair.address, &amount_in);

    setup.pair.swap(&0, &amount_out, &recipient);

    let fees = setup.protocol_fees();
    assert_eq!(fees.fee_a, 15);
    assert_eq!(fees.fee_b, 0);
    assert_eq!(setup.pair.get_protocol_fee_balance(), (15, 0));
    setup.assert_balances_match_reserves_and_accrual();

    let (reserves_before_sync_a, reserves_before_sync_b, _) = setup.pair.get_reserves();
    setup.pair.sync();
    assert_eq!(setup.pair.get_reserves().0, reserves_before_sync_a);
    assert_eq!(setup.pair.get_reserves().1, reserves_before_sync_b);
    setup.assert_balances_match_reserves_and_accrual();

    let deposit = 100_000_i128;
    setup.token_a.mint(&setup.pair.address, &deposit);
    setup.token_b.mint(&setup.pair.address, &deposit);
    setup.pair.mint(&Address::generate(&setup.env));
    assert_eq!(setup.pair.get_reserves().0, reserves_before_sync_a + deposit);
    assert_eq!(setup.pair.get_reserves().1, reserves_before_sync_b + deposit);
    setup.assert_balances_match_reserves_and_accrual();

    let failed_collection = setup.pair.try_collect_protocol_fees();
    assert!(matches!(failed_collection, Err(_) | Ok(Err(_))));
    assert_eq!(setup.protocol_fees().fee_a, 15);
    setup.assert_balances_match_reserves_and_accrual();

    setup.token_a.clear_fail_to();
    setup.pair.collect_protocol_fees();

    assert_eq!(setup.protocol_fees().fee_a, 0);
    assert_eq!(setup.pair.get_protocol_fee_balance(), (15, 0));
    assert_eq!(setup.token_a.balance(&setup.fee_to), 15);
    setup.assert_balances_match_reserves_and_accrual();
}

#[test]
fn flash_loan_accrues_the_configured_share_of_its_fee() {
    let setup = Setup::new();
    setup.fund_pool();

    let receiver = setup.env.register(MockFlashReceiver, ());
    let loan_amount = 10_000_i128;
    let flash_fee = crate::flash_loan::compute_flash_fee(loan_amount, 30).unwrap();
    setup.token_a.mint(&receiver, &flash_fee);

    let repay = Bytes::from_slice(&setup.env, b"repay");
    setup.pair.flash_loan(&receiver, &loan_amount, &0, &repay);

    let fees = setup.protocol_fees();
    assert_eq!(fees.fee_a, flash_fee * PROTOCOL_FEE_BPS as i128 / 10_000);
    assert_eq!(fees.fee_b, 0);
    assert_eq!(setup.token_a.balance(&setup.fee_to), 0);
    setup.assert_balances_match_reserves_and_accrual();
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 64,
        .. ProptestConfig::default()
    })]

    #[test]
    fn swap_sequences_keep_accrued_fees_outside_reserves(
        swaps in prop::collection::vec((any::<bool>(), 100i128..=1_000), 1..=8)
    ) {
        let setup = Setup::new();
        setup.fund_pool();
        let trader = Address::generate(&setup.env);
        let recipient = Address::generate(&setup.env);

        for (a_to_b, amount_in) in swaps {
            let (reserve_a, reserve_b, _) = setup.pair.get_reserves();
            let fee_bps = setup.pair.get_current_fee_bps();
            let (token_in, reserve_in, reserve_out) = if a_to_b {
                (&setup.token_a, reserve_a, reserve_b)
            } else {
                (&setup.token_b, reserve_b, reserve_a)
            };
            let amount_out =
                math::get_amount_out(amount_in, reserve_in, reserve_out, fee_bps).unwrap();

            token_in.mint(&trader, &amount_in);
            token_in.transfer(&trader, &setup.pair.address, &amount_in);
            if a_to_b {
                setup.pair.swap(&0, &amount_out, &recipient);
            } else {
                setup.pair.swap(&amount_out, &0, &recipient);
            }

            setup.assert_balances_match_reserves_and_accrual();
        }
    }
}
