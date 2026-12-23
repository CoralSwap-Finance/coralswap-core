use crate::errors::PairError;
use crate::storage::{get_fee_state, get_oracle_state, get_pair_state, get_reentrancy_guard};
use crate::{Pair, PairClient};
use soroban_sdk::{contract, contractimpl, testutils::Address as _, Address, Env};

#[contract]
struct MockFactory;

#[contractimpl]
impl MockFactory {
    pub fn is_pair(_env: Env, _pair: Address) -> bool {
        false
    }

    pub fn is_lp_token(_env: Env, _token: Address) -> bool {
        true
    }
}

fn setup_env() -> (Env, Address, Address, Address, Address, Address) {
    let env = Env::default();
    // initialize requires factory authorization (issue #302).
    env.mock_all_auths();
    let contract_id = env.register(Pair, ());
    let factory = Address::generate(&env);
    let token_a = Address::generate(&env);
    let token_b = Address::generate(&env);
    let lp_token = Address::generate(&env);
    (env, contract_id, factory, token_a, token_b, lp_token)
}

#[test]
fn happy_path_initializes_all_state() {
    let (env, contract_id, factory, token_a, token_b, lp_token) = setup_env();
    let client = PairClient::new(&env, &contract_id);

    client.initialize(&factory, &token_a, &token_b, &lp_token);

    // Reserves should be (0, 0, _)
    let (r_a, r_b, _ts) = client.get_reserves();
    assert_eq!(r_a, 0);
    assert_eq!(r_b, 0);

    // FeeState should be initialized
    env.as_contract(&contract_id, || {
        let fee = get_fee_state(&env).expect("FeeState missing");
        assert_eq!(fee.baseline_fee_bps, 30);
        assert_eq!(fee.min_fee_bps, 10);
        assert_eq!(fee.max_fee_bps, 100);
        assert_eq!(fee.vol_accumulator, 0);
    });

    // ReentrancyGuard should be unlocked
    env.as_contract(&contract_id, || {
        let guard = get_reentrancy_guard(&env);
        assert!(!guard.locked);
    });
}

#[test]
fn double_init_returns_already_initialized() {
    let (env, contract_id, factory, token_a, token_b, lp_token) = setup_env();
    let client = PairClient::new(&env, &contract_id);

    client.initialize(&factory, &token_a, &token_b, &lp_token);

    let result = client.try_initialize(&factory, &token_a, &token_b, &lp_token);
    assert_eq!(result, Err(Ok(PairError::AlreadyInitialized)));
}

#[test]
fn identical_tokens_returns_error() {
    let (env, contract_id, factory, token_a, _token_b, lp_token) = setup_env();
    let client = PairClient::new(&env, &contract_id);

    let result = client.try_initialize(&factory, &token_a, &token_a, &lp_token);
    assert_eq!(result, Err(Ok(PairError::InvalidInput)));
}

#[test]
fn nested_pool_using_existing_lp_token_returns_error() {
    let env = Env::default();
    let contract_id = env.register(Pair, ());
    env.mock_all_auths();
    let factory_id = env.register(MockFactory, ());
    let token_b = Address::generate(&env);
    let lp_token = Address::generate(&env);
    let client = PairClient::new(&env, &contract_id);

    let result = client.try_initialize(&factory_id, &lp_token, &token_b, &Address::generate(&env));
    assert_eq!(result, Err(Ok(PairError::InvalidInput)));
}

#[test]
fn get_reserves_returns_zeros_after_init() {
    let (env, contract_id, factory, token_a, token_b, lp_token) = setup_env();
    let client = PairClient::new(&env, &contract_id);

    client.initialize(&factory, &token_a, &token_b, &lp_token);

    let (r_a, r_b, ts) = client.get_reserves();
    assert_eq!(r_a, 0);
    assert_eq!(r_b, 0);
    assert_eq!(ts, 0); // default test env timestamp
}

#[test]
fn fee_state_has_sane_defaults() {
    let (env, contract_id, factory, token_a, token_b, lp_token) = setup_env();
    let client = PairClient::new(&env, &contract_id);

    client.initialize(&factory, &token_a, &token_b, &lp_token);

    // Default fee should be 30 bps (no volatility yet)
    let fee = client.get_current_fee_bps();
    assert_eq!(fee, 30);
}

#[test]
fn pair_state_stores_correct_addresses() {
    let (env, contract_id, factory, token_a, token_b, lp_token) = setup_env();
    let client = PairClient::new(&env, &contract_id);

    client.initialize(&factory, &token_a, &token_b, &lp_token);

    env.as_contract(&contract_id, || {
        let state = get_pair_state(&env).expect("PairStorage missing");
        assert_eq!(state.factory, factory);
        assert_eq!(state.token_a, token_a);
        assert_eq!(state.token_b, token_b);
        assert_eq!(state.lp_token, lp_token);
        assert_eq!(state.k_last, 0);
    });
}

#[test]
fn init_state_is_coherent() {
    let (env, contract_id, factory, token_a, token_b, lp_token) = setup_env();
    let client = PairClient::new(&env, &contract_id);

    client.initialize(&factory, &token_a, &token_b, &lp_token);

    env.as_contract(&contract_id, || {
        let state = get_pair_state(&env).expect("PairStorage missing");
        let fee = get_fee_state(&env).expect("FeeState missing");

        // Reserves and k_last all start empty together. The cumulative-price
        // accumulators live on the oracle state, not on PairStorage (issue
        // #312), and start at zero there.
        assert_eq!(state.reserve_a, 0);
        assert_eq!(state.reserve_b, 0);
        assert_eq!(state.k_last, state.reserve_a * state.reserve_b);
        assert_eq!(state.block_timestamp_last, env.ledger().timestamp());

        let oracle = get_oracle_state(&env);
        assert_eq!(oracle.price_a_cumulative, 0);
        assert_eq!(oracle.price_b_cumulative, 0);
        assert_eq!(oracle.len(), 0);

        // Fee state starts with no accumulated volatility and a consistent range.
        assert_eq!(fee.vol_accumulator, 0);
        assert_eq!(fee.last_fee_update, 0);
        assert!(fee.min_fee_bps <= fee.baseline_fee_bps);
        assert!(fee.baseline_fee_bps <= fee.max_fee_bps);
    });
}

#[test]
fn initialize_without_factory_authorization_fails_and_pair_stays_creatable() {
    // Issue #302: pair addresses are deterministic, so anyone could call
    // initialize on the not-yet-created pair address with attacker-chosen
    // tokens and permanently block the factory from creating that pair.
    let env = Env::default();
    let contract_id = env.register(Pair, ());
    let factory = Address::generate(&env);
    let token_a = Address::generate(&env);
    let token_b = Address::generate(&env);
    let lp_token = Address::generate(&env);
    let client = PairClient::new(&env, &contract_id);

    // No authorization installed: the griefing call must fail...
    let result = client.try_initialize(&factory, &token_a, &token_b, &lp_token);
    assert!(result.is_err(), "unauthorized initialize must fail, got {result:?}");

    // ...and write no state, so the pair is still creatable.
    env.as_contract(&contract_id, || {
        assert!(get_pair_state(&env).is_none());
    });

    // The factory-authorized call then succeeds.
    env.mock_all_auths();
    client.initialize(&factory, &token_a, &token_b, &lp_token);
    env.as_contract(&contract_id, || {
        let state = get_pair_state(&env).expect("PairStorage missing");
        assert_eq!(state.factory, factory);
        assert_eq!(state.token_a, token_a);
        assert_eq!(state.token_b, token_b);
    });
}

/// Stands in for the real factory: `create_pair` deploys the pair and then
/// calls `initialize` with the factory itself as `factory`.
#[contract]
struct FactoryCaller;

#[contractimpl]
impl FactoryCaller {
    pub fn is_pair(_env: Env, _pair: Address) -> bool {
        false
    }

    pub fn is_lp_token(_env: Env, _token: Address) -> bool {
        false
    }

    pub fn create_pair(
        env: Env,
        pair: Address,
        token_a: Address,
        token_b: Address,
        lp_token: Address,
    ) {
        PairClient::new(&env, &pair).initialize(
            &env.current_contract_address(),
            &token_a,
            &token_b,
            &lp_token,
        );
    }
}

#[test]
fn initialize_called_by_the_factory_contract_itself_succeeds() {
    // No auth mocks at all: a contract already in the invocation tree
    // satisfies its own require_auth, so Factory::create_pair needs no
    // extra signature to initialize the pair it just deployed.
    let env = Env::default();
    let contract_id = env.register(Pair, ());
    let factory_id = env.register(FactoryCaller, ());
    let token_a = Address::generate(&env);
    let token_b = Address::generate(&env);
    let lp_token = Address::generate(&env);

    FactoryCallerClient::new(&env, &factory_id).create_pair(
        &contract_id,
        &token_a,
        &token_b,
        &lp_token,
    );

    env.as_contract(&contract_id, || {
        let state = get_pair_state(&env).expect("PairStorage missing");
        assert_eq!(state.factory, factory_id);
    });
}
