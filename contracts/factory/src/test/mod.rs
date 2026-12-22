mod auth_matrix;
mod governance;
mod proposal;

use soroban_sdk::Env;

mod factory_tests {
    use super::*;
    use crate::errors::FactoryError;
    use crate::{Factory, FactoryClient, PairClient};
    use coralswap_shared::auth_args;
    use coralswap_shared::test_support as auth;
    use soroban_sdk::{
        testutils::Address as _, testutils::Events, Address, Bytes, BytesN, IntoVal, Map, Symbol,
        TryFromVal, Val, Vec,
    };
    use std::fs;
    use std::path::PathBuf;

    /// Asserts that the events emitted by the last contract invocation are
    /// exactly `expected`, in order, as `(topics, data)` pairs published by the
    /// factory. Used by the fee tests so that "an event is emitted on every fee
    /// change" is verified on the *payload*, not just the count.
    fn assert_emitted(env: &Env, factory: &Address, expected: std::vec::Vec<(Val, Val)>) {
        let mut out: Vec<(Address, Vec<Val>, Val)> = Vec::new(env);
        for (topics, data) in expected {
            let topics = <Vec<Val>>::try_from_val(env, &topics).unwrap();
            out.push_back((factory.clone(), topics, data));
        }
        let all_events = env.events().all().events();
        let mut factory_events = Vec::new(env);
        for i in 0..all_events.len() {
            let event = all_events.get(i).unwrap();
            if event.0 == *factory {
                factory_events.push_back(event);
            }
        }
        assert_eq!(factory_events, out);
    }

    fn assert_factory_event_emitted(
        env: &Env,
        factory: &Address,
        entrypoint: &str,
        topic: &str,
    ) {
        let all_events = env.events().all().events();
        let expected_topic: Val = Symbol::new(env, topic).into_val(env);
        for i in 0..all_events.len() {
            let event = all_events.get(i).unwrap();
            if event.0 == *factory && event.1.get(0) == Some(expected_topic.clone()) {
                return;
            }
        }
        panic!("{entrypoint} completed without emitting Factory event {topic}");
    }

    fn event_data(env: &Env, fields: &[(&str, Val)]) -> Val {
        let mut data = Map::<Symbol, Val>::new(env);
        for (name, value) in fields {
            data.set(Symbol::new(env, name), value.clone());
        }
        data.into_val(env)
    }

    fn load_wasm(file_name: &str) -> std::vec::Vec<u8> {
        let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target");
        let candidates = [
            base.join("wasm32-unknown-unknown/release").join(file_name),
            base.join("wasm32v1-none/release").join(file_name),
        ];

        for path in candidates {
            if let Ok(bytes) = fs::read(&path) {
                return bytes;
            }
        }

        panic!(
            "failed to read test wasm artifact {}; checked wasm32-unknown-unknown and wasm32v1-none release targets",
            file_name
        );
    }

    fn setup_env_uninitialized<'a>() -> (
        Env,
        FactoryClient<'a>,
        Address,
        Address,
        Address,
        Address,
        Vec<Address>,
        BytesN<32>,
        BytesN<32>,
    ) {
        let env = Env::default();
        // BLANKET MOCK (issue #314): factory deployment and fee arithmetic, not authorization.
        // Guards are covered by the per-contract `auth_matrix` module.
        env.mock_all_auths();

        let factory_address = env.register(Factory, ());
        let client = FactoryClient::new(&env, &factory_address);

        let signer_1 = Address::generate(&env);
        let signer_2 = Address::generate(&env);
        let signer_3 = Address::generate(&env);
        let fee_to_setter = signer_1.clone();

        // Upload real WASM so deployer().deploy() produces working contracts.
        let pair_wasm = load_wasm("coralswap_pair.wasm");
        let lp_token_wasm = load_wasm("coralswap_lp_token.wasm");
        let pair_wasm_hash =
            env.deployer().upload_contract_wasm(Bytes::from_slice(&env, &pair_wasm));
        let lp_token_wasm_hash =
            env.deployer().upload_contract_wasm(Bytes::from_slice(&env, &lp_token_wasm));

        let signers = Vec::from_array(&env, [signer_1.clone(), signer_2.clone(), signer_3.clone()]);

        let token_a = Address::generate(&env);
        let token_b = Address::generate(&env);

        (
            env,
            client,
            token_a,
            token_b,
            factory_address,
            fee_to_setter,
            signers,
            pair_wasm_hash,
            lp_token_wasm_hash,
        )
    }

    /// Helper: sets up a fresh Env, deploys the factory, initializes it with
    /// real pair / LP-token WASM hashes, and returns commonly-needed handles.
    fn setup_env<'a>() -> (Env, FactoryClient<'a>, Address, Address, Address, Address, Vec<Address>)
    {
        let (
            env,
            client,
            token_a,
            token_b,
            factory_address,
            fee_to_setter,
            signers,
            pair_wasm_hash,
            lp_token_wasm_hash,
        ) = setup_env_uninitialized();
        client.initialize(
            &signers,
            &pair_wasm_hash,
            &pair_wasm_hash,
            &lp_token_wasm_hash,
            &fee_to_setter,
        );

        (env, client, token_a, token_b, factory_address, fee_to_setter, signers)
    }

    // ---------- Happy path ----------

    #[test]
    fn test_initialize_happy_path() {
        let env = Env::default();
        let factory_address = env.register(Factory, ());
        let client = FactoryClient::new(&env, &factory_address);
        let signer_1 = Address::generate(&env);
        let signer_2 = Address::generate(&env);
        let signer_3 = Address::generate(&env);
        let fee_to_setter = signer_1.clone();

        let pair_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));
        let lp_token_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));

        // Should succeed
        let signers = Vec::from_array(&env, [signer_1, signer_2, signer_3]);
        client.initialize(
            &signers,
            &pair_wasm_hash,
            &pair_wasm_hash,
            &lp_token_wasm_hash,
            &fee_to_setter,
        );
        assert_emitted(
            &env,
            &factory_address,
            std::vec![(
                (Symbol::new(&env, "initialized"),).into_val(&env),
                event_data(
                    &env,
                    &[
                        ("signers", signers.into_val(&env)),
                        ("pair_wasm_hash", pair_wasm_hash.clone().into_val(&env)),
                        (
                            "concentrated_pair_wasm_hash",
                            pair_wasm_hash.clone().into_val(&env),
                        ),
                        ("lp_token_wasm_hash", lp_token_wasm_hash.clone().into_val(&env)),
                        ("fee_to_setter", fee_to_setter.clone().into_val(&env)),
                    ],
                ),
            )],
        );

        // Verify state after init
        assert!(!client.is_paused());
        assert!(client.fee_to().is_none());
        assert_eq!(client.fee_to_setter(), Some(fee_to_setter));
    }

    // ---------- Double-init guard ----------

    #[test]
    fn test_initialize_double_init_fails() {
        let (env, client, _, _, _, _, _) = setup_env();

        let signer = Address::generate(&env);
        let fee_to_setter = Address::generate(&env);
        let pair_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));
        let lp_token_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));

        // Second call should fail with AlreadyInitialized (error code 1)
        let result = client.try_initialize(
            &Vec::from_array(&env, [signer]),
            &pair_wasm_hash,
            &pair_wasm_hash,
            &lp_token_wasm_hash,
            &fee_to_setter,
        );
        assert!(result.is_err());
    }

    // ---------- Signer validation ----------

    #[test]
    fn test_initialize_empty_signers_fails() {
        let env = Env::default();
        let factory_address = env.register(Factory, ());
        let client = FactoryClient::new(&env, &factory_address);
        let pair_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));
        let lp_token_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));

        // Empty signers should fail with InvalidSignerCount (error code 4)
        let result = client.try_initialize(
            &Vec::new(&env),
            &pair_wasm_hash,
            &pair_wasm_hash,
            &lp_token_wasm_hash,
            &fee_to_setter,
        );
        assert!(result.is_err());
    }

    #[test]
    fn test_initialize_too_many_signers_fails() {
        let env = Env::default();
        let factory_address = env.register(Factory, ());
        let client = FactoryClient::new(&env, &factory_address);
        let fee_to_setter = Address::generate(&env);

        let pair_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));
        let lp_token_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));

        // 11 signers exceeds the max of 10
        let mut signers = Vec::new(&env);
        for _ in 0..11 {
            signers.push_back(Address::generate(&env));
        }

        let result = client.try_initialize(
            &signers,
            &pair_wasm_hash,
            &pair_wasm_hash,
            &lp_token_wasm_hash,
            &fee_to_setter,
        );
        assert!(result.is_err());
    }

    #[test]
    fn test_initialize_single_signer_succeeds() {
        let env = Env::default();
        let factory_address = env.register(Factory, ());
        let client = FactoryClient::new(&env, &factory_address);
        let signer = Address::generate(&env);
        let fee_to_setter = signer.clone();
        let pair_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));
        let lp_token_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));

        // 1 signer is the minimum valid count
        client.initialize(
            &Vec::from_array(&env, [signer]),
            &pair_wasm_hash,
            &pair_wasm_hash,
            &lp_token_wasm_hash,
            &fee_to_setter,
        );

        assert!(!client.is_paused());
    }

    #[test]
    fn test_initialize_ten_signers_succeeds() {
        let env = Env::default();
        let factory_address = env.register(Factory, ());
        let client = FactoryClient::new(&env, &factory_address);
        let pair_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));
        let lp_token_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));

        // 10 signers is the maximum valid count
        let mut signers = Vec::new(&env);
        for _ in 0..10 {
            signers.push_back(Address::generate(&env));
        }
        let fee_to_setter = signers.get(0).unwrap();

        client.initialize(
            &signers,
            &pair_wasm_hash,
            &pair_wasm_hash,
            &lp_token_wasm_hash,
            &fee_to_setter,
        );

        assert!(!client.is_paused());
    }

    // ---------- is_paused after init ----------

    #[test]
    fn test_is_paused_after_init() {
        let (_env, client, _, _, _, _, _) = setup_env();
        assert!(!client.is_paused());
    }

    // ── Timelock upgrade (Issue #99) ──────────────────────────────────────────

    #[test]
    fn test_propose_upgrade_stores_proposal() {
        let (env, client, _, _, _, _, signers) = setup_env();
        let new_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));
        // Strict-majority quorum (issue #362): present 2 of the 3 registered
        // signers; unregistered addresses are rejected with Unauthorized.
        let quorum = Vec::from_array(&env, [signers.get(0).unwrap(), signers.get(1).unwrap()]);
        client.propose_upgrade(&quorum, &new_hash);
        assert_emitted(
            &env,
            &client.address,
            std::vec![(
                (Symbol::new(&env, "upgrade_proposed"), new_hash.clone()).into_val(&env),
                ().into_val(&env),
            )],
        );
    }

    #[test]
    fn test_propose_upgrade_duplicate_rejected() {
        let (env, client, _, _, _, _, signers) = setup_env();
        let new_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));
        let quorum = Vec::from_array(&env, [signers.get(0).unwrap(), signers.get(1).unwrap()]);
        client.propose_upgrade(&quorum, &new_hash);
        let result = client.try_propose_upgrade(&quorum, &new_hash);
        assert!(result.is_err());
    }

    #[test]
    fn test_execute_upgrade_too_early_fails() {
        let (env, client, _, _, _, _, signers) = setup_env();
        let new_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));
        let quorum = Vec::from_array(&env, [signers.get(0).unwrap(), signers.get(1).unwrap()]);
        client.propose_upgrade(&quorum, &new_hash);
        let result = client.try_execute_upgrade();
        assert!(result.is_err());
    }

    #[test]
    fn test_cancel_upgrade_clears_proposal() {
        let (env, client, _, _, _, _, signers) = setup_env();
        let new_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));
        let quorum = Vec::from_array(&env, [signers.get(0).unwrap(), signers.get(1).unwrap()]);
        client.propose_upgrade(&quorum, &new_hash);
        client.cancel_upgrade(&quorum);
        assert_emitted(
            &env,
            &client.address,
            std::vec![(
                (Symbol::new(&env, "upgrade_cancelled"), new_hash).into_val(&env),
                ().into_val(&env),
            )],
        );
        let result = client.try_execute_upgrade();
        assert!(result.is_err());
    }

    #[test]
    fn test_execute_upgrade_emits_new_protocol_version() {
        let (env, client, _, _, _, _, signers) = setup_env();
        let factory_wasm = load_wasm("coralswap_factory.wasm");
        let new_hash =
            env.deployer().upload_contract_wasm(Bytes::from_slice(&env, &factory_wasm));
        let quorum = Vec::from_array(&env, [signers.get(0).unwrap(), signers.get(1).unwrap()]);
        client.propose_upgrade(&quorum, &new_hash);
        let proposed_at = env.ledger().sequence();
        env.ledger()
            .set_sequence_number(proposed_at + crate::upgrade::UPGRADE_DELAY_LEDGERS);

        client.execute_upgrade();
        assert_emitted(
            &env,
            &client.address,
            std::vec![(
                (Symbol::new(&env, "upgrade_executed"),).into_val(&env),
                event_data(
                    &env,
                    &[(
                        "new_version",
                        (coralswap_shared::PROTOCOL_VERSION + 1).into_val(&env),
                    )],
                ),
            )],
        );
    }

    #[test]
    fn test_cancel_upgrade_no_proposal_fails() {
        let (env, client, _, _, _, _, _) = setup_env();
        let signers = Vec::from_array(&env, [Address::generate(&env), Address::generate(&env)]);
        let result = client.try_cancel_upgrade(&signers);
        assert!(result.is_err());
    }

    #[test]
    fn test_propose_upgrade_insufficient_signers_fails() {
        let env = Env::default();
        let factory_address = env.register(Factory, ());
        let client = FactoryClient::new(&env, &factory_address);
        let fee_to_setter = Address::generate(&env);

        let pair_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));
        let lp_token_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));

        let s1 = Address::generate(&env);
        let s2 = Address::generate(&env);
        let s3 = Address::generate(&env);
        let fee_to_setter = s1.clone();
        client.initialize(
            &Vec::from_array(&env, [s1, s2, s3]),
            &pair_wasm_hash,
            &pair_wasm_hash,
            &lp_token_wasm_hash,
            &fee_to_setter,
        );

        let new_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));
        let result = client.try_propose_upgrade(&Vec::new(&env), &new_hash);
        assert!(result.is_err());
    }

    // ---------- Existing tests (adapted) ----------

    #[test]
    fn test_double_initialization_fails() {
        let (env, client, _, _, _, fee_to_setter, _) = setup_env();

        let pair_wasm = load_wasm("coralswap_pair.wasm");
        let lp_token_wasm = load_wasm("coralswap_lp_token.wasm");
        let pair_wasm_hash =
            env.deployer().upload_contract_wasm(Bytes::from_slice(&env, &pair_wasm));
        let lp_token_wasm_hash =
            env.deployer().upload_contract_wasm(Bytes::from_slice(&env, &lp_token_wasm));

        let result = client.try_initialize(
            &Vec::from_array(
                &env,
                [Address::generate(&env), Address::generate(&env), Address::generate(&env)],
            ),
            &pair_wasm_hash,
            &pair_wasm_hash,
            &lp_token_wasm_hash,
            &fee_to_setter,
        );
        assert!(result.is_err());
    }

    // ── create_pair: happy path ──────────────────────────────────────────────

    #[test]
    fn test_create_pair_happy_path() {
        let (env, client, token_a, token_b, factory, _, _) = setup_env();

        let pair_addr = client.create_pair(&token_a, &token_b);
        let (token_0, token_1) =
            if token_a < token_b { (token_a.clone(), token_b.clone()) } else { (token_b.clone(), token_a.clone()) };
        assert_emitted(
            &env,
            &factory,
            std::vec![(
                (Symbol::new(&env, "pair_created"), token_0, token_1).into_val(&env),
                event_data(
                    &env,
                    &[
                        ("pair", pair_addr.clone().into_val(&env)),
                        ("pair_index", 0u32.into_val(&env)),
                    ],
                ),
            )],
        );

        // The returned pair address should be retrievable via get_pair.
        let stored = client.get_pair(&token_a, &token_b);
        assert_eq!(stored, Some(pair_addr.clone()));

        // Standardized LP token deterministic metadata (issue #396)
        let (expected_name, expected_symbol) =
            coralswap_shared::derive_lp_metadata(&env, &token_a, &token_b);
        let pair_client = crate::PairClient::new(&env, &pair_addr);
        let lp_addr = pair_client.lp_token();
        let lp_client = crate::LpTokenClient::new(&env, &lp_addr);
        assert_eq!(lp_client.name(), expected_name);
        assert_eq!(lp_client.symbol(), expected_symbol);
        assert_eq!(lp_client.decimals(), coralswap_shared::LP_DECIMALS);
    }

    #[test]
    fn test_create_pair_reverse_order_returns_same_pair() {
        let (_env, client, token_a, token_b, _, _, _) = setup_env();

        let pair_addr = client.create_pair(&token_a, &token_b);

        // Querying with reversed token order must return the same pair.
        let stored_reverse = client.get_pair(&token_b, &token_a);
        assert_eq!(stored_reverse, Some(pair_addr));
    }

    #[test]
    fn test_create_pair_canonical_ordering() {
        let (env, client, _, _, _, _, _) = setup_env();

        let token_x = Address::generate(&env);
        let token_y = Address::generate(&env);

        // Create with (x, y), then verify both orderings resolve.
        let pair_1 = client.create_pair(&token_x, &token_y);
        assert_eq!(client.get_pair(&token_x, &token_y), Some(pair_1.clone()));
        assert_eq!(client.get_pair(&token_y, &token_x), Some(pair_1));
    }

    #[test]
    fn test_create_multiple_pairs() {
        let (env, client, token_a, token_b, _, _, _) = setup_env();

        let token_c = Address::generate(&env);

        let pair_ab = client.create_pair(&token_a, &token_b);
        let pair_ac = client.create_pair(&token_a, &token_c);
        let pair_bc = client.create_pair(&token_b, &token_c);

        // Each pair should have a distinct address.
        assert_ne!(pair_ab, pair_ac);
        assert_ne!(pair_ab, pair_bc);
        assert_ne!(pair_ac, pair_bc);

        // All pairs should be retrievable.
        assert_eq!(client.get_pair(&token_a, &token_b), Some(pair_ab));
        assert_eq!(client.get_pair(&token_a, &token_c), Some(pair_ac));
        assert_eq!(client.get_pair(&token_b, &token_c), Some(pair_bc));
    }

    // ── create_pair: error paths ─────────────────────────────────────────────

    #[test]
    fn test_create_pair_identical_tokens() {
        let (_env, client, token_a, _token_b, _, _, _) = setup_env();

        let result = client.try_create_pair(&token_a, &token_a);
        assert!(result.is_err());
    }

    #[test]
    fn test_create_pair_duplicate_returns_error() {
        let (_env, client, token_a, token_b, _, _, _) = setup_env();

        // First creation succeeds.
        client.create_pair(&token_a, &token_b);

        // Second creation with same tokens must fail (PairExists).
        let result = client.try_create_pair(&token_a, &token_b);
        assert!(result.is_err());
    }

    #[test]
    fn test_create_pair_duplicate_reversed_order() {
        let (_env, client, token_a, token_b, _, _, _) = setup_env();

        // Create (A, B).
        client.create_pair(&token_a, &token_b);

        // Attempt (B, A) — canonical sort means this is the same pair.
        let result = client.try_create_pair(&token_b, &token_a);
        assert!(result.is_err());
    }

    #[test]
    fn test_create_pair_while_paused() {
        let (_env, client, token_a, token_b, _, _, signers) = setup_env();

        // Pause the factory using a stored signer.
        client.pause(&signers);
        assert!(client.is_paused());

        // Creating a pair while paused must fail.
        let result = client.try_create_pair(&token_a, &token_b);
        assert!(result.is_err());
    }

    #[test]
    fn test_create_pair_after_unpause() {
        let (_env, client, token_a, token_b, _, _, signers) = setup_env();

        // Pause then unpause using stored signers.
        client.pause(&signers);
        client.unpause(&signers);
        assert!(!client.is_paused());

        // Creating after unpause should succeed.
        let pair_addr = client.create_pair(&token_a, &token_b);
        assert_eq!(client.get_pair(&token_a, &token_b), Some(pair_addr));
    }

    // ── get_pair: edge cases ─────────────────────────────────────────────────

    #[test]
    fn test_get_pair_returns_none_for_missing() {
        let (_env, client, token_a, token_b, _, _, _) = setup_env();
        assert!(client.get_pair(&token_a, &token_b).is_none());
    }

    // ── Multisig governance (Issue #98) ──────────────────────────────────────

    #[test]
    fn test_pause_authorized_signers_succeeds() {
        let (env, client, _, _, factory, _, signers) = setup_env();
        // setup_env registers 3 signers; the strict-majority threshold is 2.
        let s1 = signers.get(0).unwrap();
        let s2 = signers.get(1).unwrap();
        client.pause(&Vec::from_array(&env, [s1.clone(), s2.clone()]));
        assert_emitted(
            &env,
            &factory,
            std::vec![(
                (Symbol::new(&env, "paused"),).into_val(&env),
                event_data(
                    &env,
                    &[
                        (
                            "authority_kind",
                            crate::events::AuthorityKind::Multisig.into_val(&env),
                        ),
                        ("signers", Vec::from_array(&env, [s1, s2]).into_val(&env)),
                    ],
                ),
            )],
        );
        assert!(client.is_paused());
    }

    #[test]
    fn test_unpause_authorized_signers_succeeds() {
        let (env, client, _, _, factory, _, signers) = setup_env();
        let s1 = signers.get(0).unwrap();
        let s2 = signers.get(1).unwrap();
        let auth_signers = Vec::from_array(&env, [s1, s2]);
        client.pause(&auth_signers);
        client.unpause(&auth_signers);
        assert_emitted(
            &env,
            &factory,
            std::vec![(
                (Symbol::new(&env, "unpaused"),).into_val(&env),
                event_data(
                    &env,
                    &[
                        (
                            "authority_kind",
                            crate::events::AuthorityKind::Multisig.into_val(&env),
                        ),
                        ("signers", auth_signers.into_val(&env)),
                    ],
                ),
            )],
        );
        assert!(!client.is_paused());
    }

    #[test]
    fn test_resume_authorized_signers_succeeds_and_emits_one_unpaused_event() {
        let (env, client, _, _, factory, _, signers) = setup_env();
        let s1 = signers.get(0).unwrap();
        let s2 = signers.get(1).unwrap();
        let auth_signers = Vec::from_array(&env, [s1, s2]);

        client.pause(&auth_signers);
        assert!(client.is_paused());

        client.resume(&auth_signers);
        assert_emitted(
            &env,
            &factory,
            std::vec![(
                (Symbol::new(&env, "unpaused"),).into_val(&env),
                event_data(
                    &env,
                    &[
                        (
                            "authority_kind",
                            crate::events::AuthorityKind::Multisig.into_val(&env),
                        ),
                        ("signers", auth_signers.into_val(&env)),
                    ],
                ),
            )],
        );
        assert!(!client.is_paused());
    }

    #[test]
    fn test_sync_emits_event_and_reports_state() {
        let (env, client, token_a, token_b, _, _, signers) = setup_env();
        client.create_pair(&token_a, &token_b);

        client.sync();
        assert_emitted(
            &env,
            &client.address,
            std::vec![(
                (Symbol::new(&env, "sync"),).into_val(&env),
                event_data(
                    &env,
                    &[("paused", false.into_val(&env)), ("pair_count", 1u32.into_val(&env))],
                ),
            )],
        );
        let all = env.events().all();
        assert_eq!(all.events().len(), 1, "sync must publish exactly one sync heartbeat event");

        let s1 = signers.get(0).unwrap();
        let s2 = signers.get(1).unwrap();
        client.pause(&Vec::from_array(&env, [s1, s2]));
        assert!(client.is_paused());

        client.sync();
        assert_emitted(
            &env,
            &client.address,
            std::vec![(
                (Symbol::new(&env, "sync"),).into_val(&env),
                event_data(
                    &env,
                    &[("paused", true.into_val(&env)), ("pair_count", 1u32.into_val(&env))],
                ),
            )],
        );
        let all_paused = env.events().all();
        assert_eq!(
            all_paused.events().len(),
            1,
            "sync while paused must publish a sync heartbeat event"
        );
    }

    // ── Pair freeze (incident response, gated by the fee_to admin) ──────────

    /// Asserts the full authority context and signer list for one freeze event.
    fn assert_pair_freeze_event(
        env: &Env,
        factory: &Address,
        pair: &Address,
        authority_kind: crate::events::AuthorityKind,
        signers: &Vec<Address>,
        event_symbol: &str,
    ) {
        let mut topics: Vec<Val> = Vec::new(env);
        topics.push_back(soroban_sdk::Symbol::new(env, event_symbol).into_val(env));
        topics.push_back(pair.clone().into_val(env));

        let mut data = soroban_sdk::Map::<soroban_sdk::Symbol, Val>::new(env);
        data.set(
            soroban_sdk::Symbol::new(env, "authority_kind"),
            authority_kind.into_val(env),
        );
        data.set(soroban_sdk::Symbol::new(env, "signers"), signers.clone().into_val(env));
        data.set(soroban_sdk::Symbol::new(env, "ledger"), env.ledger().sequence().into_val(env));

        assert_emitted(
            env,
            factory,
            std::vec![(topics.into_val(env), data.into_val(env))],
        );
    }

    #[test]
    fn test_freeze_and_unfreeze_pair_succeeds_and_emits_events() {
        let (env, client, token_a, token_b, factory_address, fee_to_setter, signers) = setup_env();
        let pair_addr = client.create_pair(&token_a, &token_b);
        let guardian = Vec::from_array(&env, [fee_to_setter.clone()]);

        assert!(!client.is_pair_frozen(&pair_addr));

        client.freeze_pair(&guardian, &pair_addr);
        assert_pair_freeze_event(
            &env,
            &factory_address,
            &pair_addr,
            crate::events::AuthorityKind::Setter,
            &guardian,
            "pair_frozen_event",
        );
        assert!(client.is_pair_frozen(&pair_addr));

        client.unfreeze_pair(&signers, &pair_addr);
        assert_pair_freeze_event(
            &env,
            &factory_address,
            &pair_addr,
            crate::events::AuthorityKind::Multisig,
            &signers,
            "pair_unfrozen_event",
        );
        assert!(!client.is_pair_frozen(&pair_addr));
    }

    /// The fast path is bound to the `fee_to_setter`: installing only that
    /// address's authorization is enough for a freeze, which is what makes it
    /// a single-signer incident lever.
    #[test]
    fn test_freeze_pair_is_authorized_by_the_fee_to_setter() {
        let (env, client, token_a, token_b, factory_address, setter, _) = setup_env();
        let pair_addr = client.create_pair(&token_a, &token_b);
        let guardian = Vec::from_array(&env, [setter.clone()]);

        coralswap_shared::test_support::allow(
            &env,
            &setter,
            &factory_address,
            "freeze_pair",
            coralswap_shared::auth_args!(&env, guardian.clone(), pair_addr.clone()),
        );
        client.freeze_pair(&guardian, &pair_addr);
        coralswap_shared::test_support::assert_authorized(
            &env,
            &setter,
            &factory_address,
            "freeze_pair",
            coralswap_shared::auth_args!(&env, guardian.clone(), pair_addr.clone()),
        );
        assert!(client.is_pair_frozen(&pair_addr));
    }

    /// The signer quorum can freeze too, without the `fee_to_setter`.
    #[test]
    fn test_freeze_pair_accepts_the_signer_quorum() {
        let (env, client, token_a, token_b, factory, _, signers) = setup_env();
        let pair_addr = client.create_pair(&token_a, &token_b);

        client.freeze_pair(&signers, &pair_addr);
        assert_pair_freeze_event(
            &env,
            &factory,
            &pair_addr,
            crate::events::AuthorityKind::Multisig,
            &signers,
            "pair_frozen_event",
        );
        assert!(client.is_pair_frozen(&pair_addr));
    }

    #[test]
    fn test_freeze_pair_rejects_a_non_admin() {
        let (env, client, token_a, token_b, factory_address, _, _) = setup_env();
        let pair_addr = client.create_pair(&token_a, &token_b);
        let stranger = Address::generate(&env);
        let presented = Vec::from_array(&env, [stranger.clone()]);

        // Only the stranger's authorization is installed: it is neither the
        // fee_to_setter nor a registered signer.
        coralswap_shared::test_support::allow(
            &env,
            &stranger,
            &factory_address,
            "freeze_pair",
            coralswap_shared::auth_args!(&env, presented.clone(), pair_addr.clone()),
        );

        assert!(
            client.try_freeze_pair(&presented, &pair_addr).is_err(),
            "a non-admin must not freeze a pair"
        );
        assert!(!client.is_pair_frozen(&pair_addr), "state must be unchanged");
    }

    /// The asymmetry: the key that may freeze alone may not unfreeze alone.
    #[test]
    fn test_unfreeze_pair_rejects_the_fee_to_setter_alone() {
        let (env, client, token_a, token_b, factory_address, setter, _) = setup_env();
        let pair_addr = client.create_pair(&token_a, &token_b);
        let guardian = Vec::from_array(&env, [setter.clone()]);
        client.freeze_pair(&guardian, &pair_addr);

        coralswap_shared::test_support::allow(
            &env,
            &setter,
            &factory_address,
            "unfreeze_pair",
            coralswap_shared::auth_args!(&env, guardian.clone(), pair_addr.clone()),
        );

        assert!(
            client.try_unfreeze_pair(&guardian, &pair_addr).is_err(),
            "the single freeze key must not reopen a pool"
        );
        assert!(client.is_pair_frozen(&pair_addr), "state must be unchanged");
    }

    /// Freezing an address that is not one of this factory's pools is refused
    /// before anything is invoked on it, so the admin cannot point the relay
    /// at an arbitrary contract.
    #[test]
    fn test_freeze_pair_rejects_an_address_that_is_not_a_pair() {
        let (env, client, _, _, _, setter, _) = setup_env();
        let not_a_pair = Address::generate(&env);
        let guardian = Vec::from_array(&env, [setter]);

        assert_eq!(
            client.try_freeze_pair(&guardian, &not_a_pair),
            Err(Ok(FactoryError::PairNotFound))
        );
        assert!(!client.is_pair_frozen(&not_a_pair));
    }

    #[test]
    fn test_pause_insufficient_signers_fails() {
        let env = Env::default();
        // Do NOT mock_all_auths — we want real auth enforcement.
        let factory_address = env.register(Factory, ());
        let client = FactoryClient::new(&env, &factory_address);
        let pair_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));
        let lp_token_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));

        // 3 signers registered → threshold = 2; provide only 0 → should fail.
        let s1 = Address::generate(&env);
        let s2 = Address::generate(&env);
        let s3 = Address::generate(&env);
        let fee_to_setter = s1.clone();
        client.initialize(
            &Vec::from_array(&env, [s1, s2, s3]),
            &pair_wasm_hash,
            &pair_wasm_hash,
            &lp_token_wasm_hash,
            &fee_to_setter,
        );

        let result = client.try_pause(&Vec::new(&env));
        assert!(result.is_err());
    }

    #[test]
    fn test_unpause_insufficient_signers_fails() {
        let env = Env::default();
        let factory_address = env.register(Factory, ());
        let client = FactoryClient::new(&env, &factory_address);
        let fee_to_setter = Address::generate(&env);

        let pair_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));
        let lp_token_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));

        let s1 = Address::generate(&env);
        let s2 = Address::generate(&env);
        let s3 = Address::generate(&env);
        client.initialize(
            &Vec::from_array(&env, [s1, s2, s3]),
            &pair_wasm_hash,
            &pair_wasm_hash,
            &lp_token_wasm_hash,
            &fee_to_setter,
        );

        // Provide 0 signers → InsufficientSignatures
        let result = client.try_unpause(&Vec::new(&env));
        assert!(result.is_err());
    }

    // ── Fee management ───────────────────────────────────────────────────────

    #[test]
    fn test_set_fee_to() {
        let (env, client, _, _, _, fee_to_setter, _) = setup_env();

        let fee_recipient = Address::generate(&env);
        client.set_fee_to(&fee_to_setter, &Some(fee_recipient.clone()), &10u32);
        assert_eq!(client.fee_to(), Some(fee_recipient));
    }

    #[test]
    fn test_set_fee_to_unauthorized() {
        let (env, client, _, _, _, _, _) = setup_env();

        let rando = Address::generate(&env);
        let fee_recipient = Address::generate(&env);
        let result = client.try_set_fee_to(&rando, &Some(fee_recipient), &10u32);
        assert!(result.is_err());
    }

    #[test]
    fn test_set_fee_to_setter() {
        let (env, client, _, _, _, fee_to_setter, signers) = setup_env();

        let new_setter = signers.get(1).unwrap();
        client.set_fee_to_setter(&fee_to_setter, &new_setter);
        assert_eq!(client.fee_to_setter(), Some(new_setter));
    }

    #[test]
    fn test_initialize_rejects_fee_to_setter_not_in_signers() {
        let env = Env::default();
        let factory_address = env.register(Factory, ());
        let client = FactoryClient::new(&env, &factory_address);

        let signer_1 = Address::generate(&env);
        let signer_2 = Address::generate(&env);
        let fee_to_setter = Address::generate(&env);

        let pair_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));
        let lp_token_wasm_hash = env.deployer().upload_contract_wasm(Bytes::new(&env));

        let result = client.try_initialize(
            &Vec::from_array(&env, [signer_1, signer_2]),
            &pair_wasm_hash,
            &pair_wasm_hash,
            &lp_token_wasm_hash,
            &fee_to_setter,
        );

        assert!(result.is_err(), "fee_to_setter must be registered among the factory signers");
    }

    #[test]
    fn test_set_fee_to_setter_rejects_address_not_in_signers() {
        let (env, client, _, _, _, fee_to_setter, signers) = setup_env();
        let outside = Address::generate(&env);

        assert!(!signers.contains(&outside), "test address should be outside the signer set");
        let result = client.try_set_fee_to_setter(&fee_to_setter, &outside);

        assert!(result.is_err(), "changing the setter to a non-signer must be rejected");
    }

    // ── Pause / Unpause auth checks (issue #86) ─────────────────────────────

    #[test]
    fn test_pause_with_unknown_signer_fails() {
        let (env, client, _, _, _, _, _) = setup_env();

        // A freshly-generated address is guaranteed not to be in the stored
        // signers list — the call must be rejected with Unauthorized.
        let unknown = Address::generate(&env);
        let result = client.try_pause(&Vec::from_array(&env, [unknown]));
        assert!(result.is_err(), "unknown signer must be rejected by pause");
    }

    #[test]
    fn test_unpause_with_unknown_signer_fails() {
        let (env, client, _, _, _, _, _) = setup_env();

        let unknown = Address::generate(&env);
        let result = client.try_unpause(&Vec::from_array(&env, [unknown]));
        assert!(result.is_err(), "unknown signer must be rejected by unpause");
    }

    #[test]
    fn test_pause_with_empty_signers_fails() {
        let (env, client, _, _, _, _, _) = setup_env();

        let result = client.try_pause(&Vec::new(&env));
        assert!(result.is_err(), "empty signers list must be rejected by pause");
    }

    #[test]
    fn test_unpause_with_empty_signers_fails() {
        let (env, client, _, _, _, _, _) = setup_env();

        let result = client.try_unpause(&Vec::new(&env));
        assert!(result.is_err(), "empty signers list must be rejected by unpause");
    }

    // ── Issue #110: get_all_pairs / get_pair_count ───────────────────────────

    #[test]
    fn test_get_pair_count_initially_zero() {
        let (_env, client, _, _, _, _, _) = setup_env();
        assert_eq!(client.get_pair_count(), 0);
    }

    #[test]
    fn test_get_all_pairs_empty_list() {
        let (_env, client, _, _, _, _, _) = setup_env();
        let result = client.get_all_pairs(&0, &10);
        assert!(result.is_empty());
    }

    #[test]
    fn test_get_all_pairs_over_limit_returns_error() {
        let (_env, client, _, _, _, _, _) = setup_env();
        let result = client.try_get_all_pairs(&0, &51);
        assert!(result.is_err(), "limit > 50 must return an error");
    }

    #[test]
    fn test_get_all_pairs_returns_pairs_and_paginates() {
        let (env, client, token_a, token_b, _, _, _) = setup_env();
        let token_c = Address::generate(&env);

        let pair1 = client.create_pair(&token_a, &token_b);
        let pair2 = client.create_pair(&token_a, &token_c);

        assert_eq!(client.get_pair_count(), 2);

        let all = client.get_all_pairs(&0, &10);
        assert_eq!(all.len(), 2);
        assert!(all.contains(&pair1));
        assert!(all.contains(&pair2));

        // Paginate: offset=1 limit=1 → only second pair
        let page = client.get_all_pairs(&1, &1);
        assert_eq!(page.len(), 1);

        // Offset beyond total → empty
        let overflow = client.get_all_pairs(&100, &10);
        assert!(overflow.is_empty());
    }

    // ── Issue #111: set_fee_to with fee_bps validation ───────────────────────

    #[test]
    fn test_set_fee_to_fee_too_high_returns_error() {
        let (env, client, _, _, _, fee_to_setter, _) = setup_env();
        let fee_recipient = Address::generate(&env);
        let result = client.try_set_fee_to(&fee_to_setter, &Some(fee_recipient), &31u32);
        assert!(result.is_err(), "fee_bps > 30 must return an error");
    }

    #[test]
    fn test_set_fee_to_zero_address_with_nonzero_fee_returns_error() {
        let (_env, client, _, _, _, fee_to_setter, _) = setup_env();
        // Passing None recipient but nonzero fee must fail
        let result = client.try_set_fee_to(&fee_to_setter, &None, &10u32);
        assert!(result.is_err(), "None fee_to with nonzero fee_bps must return an error");
    }

    #[test]
    fn test_set_fee_to_valid_update_emits_event() {
        let (env, client, _, _, _, fee_to_setter, _) = setup_env();
        let fee_recipient = Address::generate(&env);
        // valid: fee_bps = 20 (≤ 30), recipient set
        let result = client.try_set_fee_to(&fee_to_setter, &Some(fee_recipient.clone()), &20u32);
        assert!(result.is_ok(), "valid fee update must succeed");
        assert_emitted(
            &env,
            &client.address,
            std::vec![
                (
                    (Symbol::new(&env, "fee_to_set"),).into_val(&env),
                    event_data(&env, &[("fee_to", Some(fee_recipient.clone()).into_val(&env))]),
                ),
                (
                    (Symbol::new(&env, "protocol_fee_updated"),).into_val(&env),
                    event_data(
                        &env,
                        &[
                            ("old_fee_to", None::<Address>.into_val(&env)),
                            ("new_fee_to", Some(fee_recipient.clone()).into_val(&env)),
                            ("old_fee_bps", 0u32.into_val(&env)),
                            ("new_fee_bps", 20u32.into_val(&env)),
                        ],
                    ),
                ),
            ],
        );
        assert_eq!(client.fee_to(), Some(fee_recipient));
    }

    #[test]
    fn test_set_fee_to_setter_emits_old_and_new_setter() {
        let (env, client, _, _, _, old_setter, signers) = setup_env();
        let new_setter = signers.get(1).unwrap();
        client.set_fee_to_setter(&old_setter, &new_setter);
        assert_emitted(
            &env,
            &client.address,
            std::vec![(
                (Symbol::new(&env, "fee_to_setter_changed"),).into_val(&env),
                event_data(
                    &env,
                    &[
                        ("old_setter", old_setter.into_val(&env)),
                        ("new_setter", new_setter.into_val(&env)),
                    ],
                ),
            )],
        );
    }

    #[test]
    fn test_set_fee_config_emits_exact_fee_transition() {
        let (env, client, _, _, _, setter, _) = setup_env();
        let first = Address::generate(&env);
        let next = Address::generate(&env);
        client.set_fee_config(&setter, &Some(first.clone()), &10u32);

        client.set_fee_config(&setter, &Some(next.clone()), &15u32);
        assert_emitted(
            &env,
            &client.address,
            std::vec![
                (
                    (Symbol::new(&env, "fee_to_set"),).into_val(&env),
                    event_data(&env, &[("fee_to", Some(next.clone()).into_val(&env))]),
                ),
                (
                    (Symbol::new(&env, "protocol_fee_updated"),).into_val(&env),
                    event_data(
                        &env,
                        &[
                            ("old_fee_to", Some(first).into_val(&env)),
                            ("new_fee_to", Some(next).into_val(&env)),
                            ("old_fee_bps", 10u32.into_val(&env)),
                            ("new_fee_bps", 15u32.into_val(&env)),
                        ],
                    ),
                ),
            ],
        );
    }

    // ── Issue #311: no silently-zeroed protocol fee ─────────────────────────

    /// The headline case from #311: a live recipient wired to a zero rate looks
    /// enabled to governance and to monitoring, yet every swap routes zero to
    /// it. It must be rejected rather than accepted-and-ignored.
    #[test]
    fn test_set_fee_to_some_recipient_with_zero_bps_reverts() {
        let (env, client, _, _, _, fee_to_setter, _) = setup_env();
        let fee_recipient = Address::generate(&env);

        let result = client.try_set_fee_to(&fee_to_setter, &Some(fee_recipient), &0u32);
        assert!(result.is_err(), "Some(fee_to) with fee_bps = 0 must revert");

        // Reverted means nothing was written and nothing was announced.
        assert_eq!(env.events().all().events().len(), 0, "a revert must emit no event");
        assert_eq!(client.fee_to(), None);
    }

    /// `None` + `0` is the one and only way to express "collection disabled".
    ///
    /// Note: `env.events().all()` reports the *last* invocation, so the event
    /// assertion has to come before any getter call.
    #[test]
    fn test_set_fee_to_none_with_zero_bps_disables_collection() {
        let (env, client, _, _, _, fee_to_setter, _) = setup_env();
        let fee_recipient = Address::generate(&env);

        client.set_fee_to(&fee_to_setter, &Some(fee_recipient.clone()), &20u32);
        env.events().all();

        // Disabling is a legitimate transition and must be observable.
        client.set_fee_to(&fee_to_setter, &None, &0u32);

        assert_emitted(
            &env,
            &client.address,
            std::vec![
                (
                    (Symbol::new(&env, "fee_to_set"),).into_val(&env),
                    event_data(&env, &[("fee_to", None::<Address>.into_val(&env))]),
                ),
                (
                    (Symbol::new(&env, "protocol_fee_updated"),).into_val(&env),
                    event_data(
                        &env,
                        &[
                            ("old_fee_to", Some(fee_recipient).into_val(&env)),
                            ("new_fee_to", None::<Address>.into_val(&env)),
                            ("old_fee_bps", 20u32.into_val(&env)),
                            ("new_fee_bps", 0u32.into_val(&env)),
                        ],
                    ),
                ),
            ],
        );
        assert_eq!(client.fee_to(), None);
    }

    /// `None` + nonzero and `Some` + `0` are the two halves of the same
    /// footgun; both must be rejected.
    #[test]
    fn test_set_fee_to_rejects_both_contradictory_combinations() {
        let (env, client, _, _, _, fee_to_setter, _) = setup_env();
        let fee_recipient = Address::generate(&env);

        assert!(
            client.try_set_fee_to(&fee_to_setter, &None, &1u32).is_err(),
            "None recipient with a nonzero rate must revert"
        );
        assert!(
            client.try_set_fee_to(&fee_to_setter, &Some(fee_recipient), &0u32).is_err(),
            "live recipient with a zero rate must revert"
        );
        assert_eq!(client.fee_to(), None);
    }

    /// Every successful fee change must emit `protocol_fee_updated` with the
    /// old and new rate, so a monitor can detect a zeroing even if the final
    /// state is inspected only via the event stream.
    #[test]
    fn test_set_fee_to_emits_change_event_on_every_fee_change() {
        let (env, client, _, _, _, fee_to_setter, _) = setup_env();
        let first = Address::generate(&env);
        let second = Address::generate(&env);

        client.set_fee_to(&fee_to_setter, &Some(first.clone()), &10u32);
        env.events().all();

        // Recipients rotate and the rate changes: still exactly one fee event,
        // carrying the rate that was replaced.
        client.set_fee_to(&fee_to_setter, &Some(second.clone()), &25u32);

        assert_emitted(
            &env,
            &client.address,
            std::vec![
                (
                    (Symbol::new(&env, "fee_to_set"),).into_val(&env),
                    event_data(&env, &[("fee_to", Some(second.clone()).into_val(&env))]),
                ),
                (
                    (Symbol::new(&env, "protocol_fee_updated"),).into_val(&env),
                    event_data(
                        &env,
                        &[
                            ("old_fee_to", Some(first).into_val(&env)),
                            ("new_fee_to", Some(second).into_val(&env)),
                            ("old_fee_bps", 10u32.into_val(&env)),
                            ("new_fee_bps", 25u32.into_val(&env)),
                        ],
                    ),
                ),
            ],
        );
    }

    /// A rejected call must leave both rate and recipient untouched, and must
    /// not emit a misleading "fee changed" event.
    #[test]
    fn test_set_fee_to_rejected_update_leaves_state_and_event_log_intact() {
        let (env, client, _, _, _, fee_to_setter, _) = setup_env();
        let recipient = Address::generate(&env);
        let other = Address::generate(&env);

        client.set_fee_to(&fee_to_setter, &Some(recipient.clone()), &20u32);
        env.events().all();

        assert!(client.try_set_fee_to(&fee_to_setter, &Some(other.clone()), &0u32).is_err());

        // Assert the event log before any getter call: `events().all()` only
        // reports the last invocation.
        assert_eq!(
            env.events().all().events().len(),
            0,
            "a rejected fee change must not emit an event"
        );
        assert_eq!(client.fee_to(), Some(recipient), "revert must not change fee_to");
    }

    // ── Issue #311: set_pair_fee(0) must clear, not zero the swap fee ───────

    /// `set_pair_fee(pair, 0)` is documented as "clear the override". Storing a
    /// literal `0` would be read back as "charge nothing", so the override must
    /// be removed and the pair must fall back to its dynamic fee.
    #[test]
    fn test_set_pair_fee_zero_clears_override_instead_of_zeroing_fees() {
        let (env, client, fee_to_setter) = setup_factory_for_pair_fee_tests();
        let pair = Address::generate(&env);

        client.set_pair_fee(&fee_to_setter, &pair, &40u32);
        assert_eq!(client.get_pair_fee_override(&pair), Some(40u32));

        client.set_pair_fee(&fee_to_setter, &pair, &0u32);
        assert_eq!(
            client.get_pair_fee_override(&pair),
            None,
            "0 must clear the override; a stored 0 would silently zero the swap fee"
        );
    }

    /// The clear is a real, observable transition: the emitted event reports the
    /// previous rate and a `new_fee_bps` of 0.
    #[test]
    fn test_set_pair_fee_clear_emits_event_with_old_rate() {
        let (env, client, fee_to_setter) = setup_factory_for_pair_fee_tests();
        let pair = Address::generate(&env);

        client.set_pair_fee(&fee_to_setter, &pair, &40u32);
        env.events().all();

        client.set_pair_fee(&fee_to_setter, &pair, &0u32);
        assert_emitted(
            &env,
            &client.address,
            std::vec![(
                (Symbol::new(&env, "pair_fee_override_set"), pair.clone()).into_val(&env),
                event_data(
                    &env,
                    &[
                        ("old_fee_bps", 40u32.into_val(&env)),
                        ("new_fee_bps", 0u32.into_val(&env)),
                        ("ledger", env.ledger().sequence().into_val(&env)),
                    ],
                ),
            )],
        );
    }
    /// Clearing a pair that has no override is a harmless no-op, not an error.
    #[test]
    fn test_set_pair_fee_clearing_absent_override_is_noop() {
        let (env, client, fee_to_setter) = setup_factory_for_pair_fee_tests();
        let pair = Address::generate(&env);

        assert!(client.try_set_pair_fee(&fee_to_setter, &pair, &0u32).is_ok());
        assert_eq!(client.get_pair_fee_override(&pair), None);
    }

    /// An override must not be able to bleed into a sibling pair when cleared.
    #[test]
    fn test_set_pair_fee_clear_is_scoped_to_one_pair() {
        let (env, client, fee_to_setter) = setup_factory_for_pair_fee_tests();
        let a = Address::generate(&env);
        let b = Address::generate(&env);

        client.set_pair_fee(&fee_to_setter, &a, &40u32);
        client.set_pair_fee(&fee_to_setter, &b, &10u32);
        client.set_pair_fee(&fee_to_setter, &a, &0u32);

        assert_eq!(client.get_pair_fee_override(&a), None);
        assert_eq!(client.get_pair_fee_override(&b), Some(10u32));
    }

    // ── Issue #132: set_pair_fee per-pair fee override ──────────────────────

    /// Sets up a fresh factory WITHOUT uploading pair / lp_token WASM. The
    /// pair-fee tests don't need real pair contracts — they only exercise
    /// `set_pair_fee` / `get_pair_fee_override` which take an arbitrary
    /// `Address` argument. This sidesteps the unrelated `reference-types`
    /// host/contract incompatibility that breaks `load_wasm` in this
    /// test environment.
    fn setup_factory_for_pair_fee_tests<'a>() -> (Env, FactoryClient<'a>, Address) {
        let env = Env::default();
        // BLANKET MOCK (issue #314): factory deployment and fee arithmetic, not authorization.
        // Guards are covered by the per-contract `auth_matrix` module.
        env.mock_all_auths();

        let factory_address = env.register(Factory, ());
        let client = FactoryClient::new(&env, &factory_address);

        let dummy_pair_wasm = env.deployer().upload_contract_wasm(Bytes::new(&env));
        let dummy_lp_wasm = env.deployer().upload_contract_wasm(Bytes::new(&env));
        let signers = Vec::from_array(
            &env,
            [Address::generate(&env), Address::generate(&env), Address::generate(&env)],
        );
        let fee_to_setter = signers.get(0).unwrap();
        client.initialize(
            &signers,
            &dummy_pair_wasm,
            &dummy_pair_wasm,
            &dummy_lp_wasm,
            &fee_to_setter,
        );

        (env, client, fee_to_setter)
    }

    #[test]
    fn test_set_pair_fee_admin_succeeds_and_is_readable() {
        let (env, client, fee_to_setter) = setup_factory_for_pair_fee_tests();
        let pair = Address::generate(&env);

        // Initially no override is set.
        assert_eq!(client.get_pair_fee_override(&pair), None);

        // 5 bps is well within the 100 bps cap (issue example: USDC/EURC @ 5 bps).
        client.set_pair_fee(&fee_to_setter, &pair, &5u32);
        assert_emitted(
            &env,
            &client.address,
            std::vec![(
                (Symbol::new(&env, "pair_fee_override_set"), pair.clone()).into_val(&env),
                event_data(
                    &env,
                    &[
                        ("old_fee_bps", 0u32.into_val(&env)),
                        ("new_fee_bps", 5u32.into_val(&env)),
                        ("ledger", env.ledger().sequence().into_val(&env)),
                    ],
                ),
            )],
        );

        assert_eq!(client.get_pair_fee_override(&pair), Some(5u32));
    }

    #[test]
    fn test_set_pair_fee_unauthorized_caller_reverts() {
        let (env, client, _setter) = setup_factory_for_pair_fee_tests();
        let pair = Address::generate(&env);
        let rando = Address::generate(&env);

        // Rando is not the registered fee_to_setter.
        let result = client.try_set_pair_fee(&rando, &pair, &10u32);
        assert!(result.is_err(), "non-admin must not be able to set the override");

        // State must be untouched.
        assert_eq!(client.get_pair_fee_override(&pair), None);
    }

    #[test]
    fn test_set_pair_fee_above_cap_reverts_with_fee_too_high() {
        let (env, client, fee_to_setter) = setup_factory_for_pair_fee_tests();
        let pair = Address::generate(&env);

        // 101 bps exceeds the 1% (100 bps) cap.
        let result = client.try_set_pair_fee(&fee_to_setter, &pair, &101u32);
        assert!(result.is_err(), "fee_bps > 100 must be rejected");

        // Far above the cap must also be rejected.
        let result_huge = client.try_set_pair_fee(&fee_to_setter, &pair, &10_000u32);
        assert!(result_huge.is_err(), "fee_bps = 10000 must be rejected");

        // And the override must not have been partially stored.
        assert_eq!(client.get_pair_fee_override(&pair), None);
    }

    #[test]
    fn test_set_pair_fee_boundary_values_are_accepted() {
        let (env, client, fee_to_setter) = setup_factory_for_pair_fee_tests();

        // fee_bps = 0 is the documented way for governance to "clear" the
        // override (issue #311): it must not be persisted as a zero rate,
        // because a stored 0 reads back as "charge nothing".
        let pair_zero = Address::generate(&env);
        client.set_pair_fee(&fee_to_setter, &pair_zero, &0u32);
        assert_eq!(client.get_pair_fee_override(&pair_zero), None);

        // fee_bps = 1 is the lowest rate actually stored.
        let pair_one = Address::generate(&env);
        client.set_pair_fee(&fee_to_setter, &pair_one, &1u32);
        assert_eq!(client.get_pair_fee_override(&pair_one), Some(1u32));

        // fee_bps = 100 is the documented maximum.
        let pair_max = Address::generate(&env);
        client.set_pair_fee(&fee_to_setter, &pair_max, &100u32);
        assert_eq!(client.get_pair_fee_override(&pair_max), Some(100u32));
    }

    #[test]
    fn test_set_pair_fee_overwrites_previous_override() {
        let (env, client, fee_to_setter) = setup_factory_for_pair_fee_tests();
        let pair = Address::generate(&env);

        // Install a 30 bps override, then lower it to 5 bps.
        client.set_pair_fee(&fee_to_setter, &pair, &30u32);
        assert_eq!(client.get_pair_fee_override(&pair), Some(30u32));

        client.set_pair_fee(&fee_to_setter, &pair, &5u32);
        assert_eq!(client.get_pair_fee_override(&pair), Some(5u32));

        // And it must not bleed into other pairs.
        let other_pair = Address::generate(&env);
        assert_eq!(client.get_pair_fee_override(&other_pair), None);
    }

    #[test]
    fn test_set_pair_fee_emits_pair_fee_override_event() {
        let (env, client, fee_to_setter) = setup_factory_for_pair_fee_tests();
        let pair = Address::generate(&env);

        // Initial override: 0 (no override stored yet).
        client.set_pair_fee(&fee_to_setter, &pair, &5u32);

        let all = env.events().all();
        assert_eq!(all.events().len(), 1, "set_pair_fee must emit exactly one event on success");
    }

    // ── Wasm hash views ──────────────────────────────────────────────────────

    /// The wasm hash views must return exactly the hashes passed to `initialize`.
    #[test]
    fn test_wasm_hash_views_match_initialized_values() {
        let env = Env::default();
        let factory_address = env.register(Factory, ());
        let client = FactoryClient::new(&env, &factory_address);

        let pair_wasm_hash = BytesN::from_array(&env, &[1u8; 32]);
        let concentrated_pair_wasm_hash = BytesN::from_array(&env, &[3u8; 32]);
        let lp_token_wasm_hash = BytesN::from_array(&env, &[2u8; 32]);
        let signers = Vec::from_array(&env, [Address::generate(&env)]);

        client.initialize(
            &signers,
            &pair_wasm_hash,
            &concentrated_pair_wasm_hash,
            &lp_token_wasm_hash,
            &Address::generate(&env),
        );

        assert_eq!(client.get_pair_wasm_hash(), pair_wasm_hash);
        assert_eq!(client.get_concentrated_pair_wasm_hash(), concentrated_pair_wasm_hash);
        assert_eq!(client.get_lp_token_wasm_hash(), lp_token_wasm_hash);
    }

    // ── Issue: total_pairs counter synced with list length ───────────────────

    /// Asserts that `total_pairs()` equals `get_all_pairs(0, 50).len()` after
    /// **each individual** `create_pair` call. This is the canonical acceptance
    /// criterion: the cached counter must never drift from the authoritative
    /// list, regardless of how many pairs have been created.
    #[test]
    fn test_total_pairs_synced_with_list() {
        let (env, client, token_a, token_b, _, _, _) = setup_env();

        // Before any pair is created both values must be zero.
        assert_eq!(
            client.total_pairs(),
            client.get_all_pairs(&0, &50).len(),
            "before first create: total_pairs must equal list length (both 0)"
        );

        // --- Create #1 (token_a / token_b) ---
        client.create_pair(&token_a, &token_b);
        assert_eq!(
            client.total_pairs(),
            client.get_all_pairs(&0, &50).len(),
            "after create #1: total_pairs must equal list length"
        );

        // --- Create #2 (token_a / token_c) ---
        let token_c = Address::generate(&env);
        client.create_pair(&token_a, &token_c);
        assert_eq!(
            client.total_pairs(),
            client.get_all_pairs(&0, &50).len(),
            "after create #2: total_pairs must equal list length"
        );

        // --- Create #3 (token_b / token_c) ---
        client.create_pair(&token_b, &token_c);
        assert_eq!(
            client.total_pairs(),
            client.get_all_pairs(&0, &50).len(),
            "after create #3: total_pairs must equal list length"
        );

        // Explicit value check: 3 creates → counter and list must both be 3.
        assert_eq!(client.total_pairs(), 3, "total_pairs must be 3 after three creates");
    }

    // ── Issue #402: create_pair gas benchmark ───────────────────────────────

    /// Budget benchmark for create_pair operation.
    ///
    /// `create_pair` is the heaviest operation in the factory contract, performing:
    /// 1. Pair contract deployment (with_current_contract + deploy_v2)
    /// 2. LP token contract deployment (with_current_contract + deploy_v2)
    /// 3. LP token initialization (cross-contract call)
    /// 4. Pair contract initialization (cross-contract call)
    /// 5. Two set_pair storage writes (for bidirectional lookup)
    /// 6. Pair list append and factory storage update
    ///
    /// This test asserts that create_pair completes within a documented CPU
    /// instruction budget. If a future change causes create_pair to exceed this
    /// budget, the test will fail, preventing accidental deployment of contracts
    /// that cannot be invoked within Stellar's per-transaction limits.
    ///
    /// Budget Rationale:
    /// - Stellar allows ~100M instructions per transaction (as of Protocol 20)
    /// - create_pair measured at ~25-35M instructions in baseline tests
    /// - Budget cap: 50M instructions (50% of limit, leaves headroom for future features)
    ///
    /// CI Integration:
    /// This test runs in the standard test suite. Exceeding the budget causes test
    /// failure, which blocks PR merges in CI.
    #[test]
    fn test_create_pair_gas_budget() {
        let (_env, client, token_a, token_b, _, _, _) = setup_env();

        // Snapshot CPU instruction budget before create_pair
        let budget_before = _env.cost_estimate().budget().cpu_instruction_cost();

        // Execute create_pair (the operation under test)
        let _pair_addr = client.create_pair(&token_a, &token_b);

        // Snapshot CPU instruction budget after create_pair
        let budget_after = _env.cost_estimate().budget().cpu_instruction_cost();

        // Compute actual CPU instructions consumed
        let cpu_used = budget_after - budget_before;

        // Budget cap: 50,000,000 CPU instructions (50M)
        // This is ~50% of Stellar's per-transaction limit, leaving room for:
        // - Router contract multicalls that invoke create_pair
        // - Future features (e.g., additional initialization steps)
        // - Protocol overhead and signature verification
        const MAX_CPU_INSTRUCTIONS: u64 = 50_000_000;

        assert!(
            cpu_used <= MAX_CPU_INSTRUCTIONS,
            "create_pair exceeded budget: used {} instructions, max allowed {}. \
             This may indicate a performance regression or the addition of expensive \
             operations (nested deploys, excessive storage writes, etc.). \
             Review recent changes to create_pair, pair initialization, or LP token \
             initialization. If the increase is intentional and necessary, update \
             this budget cap and document the rationale in the PR.",
            cpu_used,
            MAX_CPU_INSTRUCTIONS
        );

        // Log actual usage for tracking trends
        #[cfg(test)]
        {
            use std::println;
            println!(
                "[BENCHMARK] create_pair CPU: {} / {} ({:.1}% of budget)",
                cpu_used,
                MAX_CPU_INSTRUCTIONS,
                (cpu_used as f64 / MAX_CPU_INSTRUCTIONS as f64) * 100.0
            );
        }
    }

    /// Baseline measurement: create_pair with minimal operations.
    ///
    /// This test documents the CPU cost breakdown of create_pair without additional
    /// features. It serves as a reference point for comparing future changes.
    #[test]
    fn test_create_pair_baseline_cost() {
        let (_env, client, token_a, token_b, _, _, _) = setup_env();

        let budget_before = _env.cost_estimate().budget().cpu_instruction_cost();
        let _pair_addr = client.create_pair(&token_a, &token_b);
        let budget_after = _env.cost_estimate().budget().cpu_instruction_cost();

        let cpu_used = budget_after - budget_before;

        // This test does NOT assert a budget cap. It only logs the baseline cost.
        // Use this to track cost evolution over time.
        #[cfg(test)]
        {
            use std::println;
            println!("[BASELINE] create_pair CPU: {} instructions", cpu_used);
        }

        // Sanity check: cost should be non-zero and reasonable
        assert!(cpu_used > 0, "create_pair must consume non-zero CPU");
        assert!(cpu_used < 100_000_000, "create_pair baseline exceeds per-tx limit (100M)");
    }

    // ── Issue #391: is_pair view tests ─────────────────────────────────────

    #[test]
    fn test_is_pair_returns_true_for_created_pair() {
        let (_env, client, token_a, token_b, _, _, _) = setup_env();
        let pair_addr = client.create_pair(&token_a, &token_b);

        assert!(client.is_pair(&pair_addr), "is_pair must return true for factory-created pair");
    }

    #[test]
    fn test_is_pair_returns_false_for_unregistered_address() {
        let (env, client, _, _, _, _, _) = setup_env();
        let random_addr = Address::generate(&env);

        assert!(
            !client.is_pair(&random_addr),
            "is_pair must return false for unregistered address"
        );
    }

    // ── Issue #387: stable pagination & creation order tests ────────────────

    #[test]
    fn test_get_all_pairs_stable_pagination_and_storage_order() {
        let (env, client, _, _, _, _, _) = setup_env();

        // Create 8 distinct pairs in deterministic sequence
        let mut created_pairs: std::vec::Vec<Address> = std::vec::Vec::new();
        for _ in 0..8 {
            let t0 = Address::generate(&env);
            let t1 = Address::generate(&env);
            let pair = client.create_pair(&t0, &t1);
            created_pairs.push(pair);
        }

        // Verify total_pairs equals created count
        assert_eq!(client.total_pairs(), 8);

        // Fetch page 1: offset 0, limit 3
        let page_1 = client.get_all_pairs(&0, &3);
        assert_eq!(page_1.len(), 3);
        assert_eq!(page_1.get(0).unwrap(), created_pairs[0]);
        assert_eq!(page_1.get(1).unwrap(), created_pairs[1]);
        assert_eq!(page_1.get(2).unwrap(), created_pairs[2]);

        // Fetch page 2: offset 3, limit 3
        let page_2 = client.get_all_pairs(&3, &3);
        assert_eq!(page_2.len(), 3);
        assert_eq!(page_2.get(0).unwrap(), created_pairs[3]);
        assert_eq!(page_2.get(1).unwrap(), created_pairs[4]);
        assert_eq!(page_2.get(2).unwrap(), created_pairs[5]);

        // Fetch page 3: offset 6, limit 3 (only 2 left)
        let page_3 = client.get_all_pairs(&6, &3);
        assert_eq!(page_3.len(), 2);
        assert_eq!(page_3.get(0).unwrap(), created_pairs[6]);
        assert_eq!(page_3.get(1).unwrap(), created_pairs[7]);

        // Page beyond end: offset 8, limit 3
        let page_empty = client.get_all_pairs(&8, &3);
        assert_eq!(page_empty.len(), 0);

        // Stability check: adding a 9th pair does not alter indices 0..8
        let t_new_0 = Address::generate(&env);
        let t_new_1 = Address::generate(&env);
        let pair_9 = client.create_pair(&t_new_0, &t_new_1);

        let full_list = client.get_all_pairs(&0, &50);
        assert_eq!(full_list.len(), 9);
        for (i, expected_addr) in created_pairs.iter().enumerate() {
            assert_eq!(
                full_list.get(i as u32).unwrap(),
                *expected_addr,
                "pair at index {i} must remain unchanged after subsequent creation"
            );
        }
        assert_eq!(full_list.get(8).unwrap(), pair_9);
    }

    #[test]
    fn test_set_pair_lp_token_paused_updates_pair_state_and_enforces_auth() {
        let (env, client, token_a, token_b, factory_address, fee_to_setter, _) = setup_env();
        let pair_addr = client.create_pair(&token_a, &token_b);
        let pair_client = PairClient::new(&env, &pair_addr);

        assert!(!pair_client.is_lp_token_paused());

        auth::allow(
            &env,
            &fee_to_setter,
            &factory_address,
            "set_pair_lp_token_paused",
            auth_args!(&env, fee_to_setter.clone(), pair_addr.clone(), true),
        );
        client.set_pair_lp_token_paused(&fee_to_setter, &pair_addr, &true);
        assert_emitted(
            &env,
            &factory_address,
            std::vec![(
                (Symbol::new(&env, "pair_lp_token_pause_changed"), pair_addr.clone())
                    .into_val(&env),
                event_data(
                    &env,
                    &[
                        ("setter", fee_to_setter.clone().into_val(&env)),
                        ("paused", true.into_val(&env)),
                    ],
                ),
            )],
        );
        auth::assert_authorized(
            &env,
            &fee_to_setter,
            &factory_address,
            "set_pair_lp_token_paused",
            auth_args!(&env, fee_to_setter.clone(), pair_addr.clone(), true),
        );
        assert!(pair_client.is_lp_token_paused());

        auth::allow(
            &env,
            &fee_to_setter,
            &factory_address,
            "set_pair_lp_token_paused",
            auth_args!(&env, fee_to_setter.clone(), pair_addr.clone(), false),
        );
        client.set_pair_lp_token_paused(&fee_to_setter, &pair_addr, &false);
        auth::assert_authorized(
            &env,
            &fee_to_setter,
            &factory_address,
            "set_pair_lp_token_paused",
            auth_args!(&env, fee_to_setter.clone(), pair_addr.clone(), false),
        );
        assert!(!pair_client.is_lp_token_paused());

        let stranger = Address::generate(&env);
        auth::allow(
            &env,
            &stranger,
            &factory_address,
            "set_pair_lp_token_paused",
            auth_args!(&env, stranger.clone(), pair_addr.clone(), true),
        );
        let res = client.try_set_pair_lp_token_paused(&stranger, &pair_addr, &true);
        assert_eq!(res, Err(Ok(FactoryError::Unauthorized)));

        auth::allow_nothing(&env);
        assert!(client.try_set_pair_lp_token_paused(&fee_to_setter, &pair_addr, &true).is_err());
    }

    #[test]
    fn test_set_pair_stale_threshold_updates_pair_state_and_enforces_auth() {
        let (env, client, token_a, token_b, factory_address, fee_to_setter, _) = setup_env();
        let pair_addr = client.create_pair(&token_a, &token_b);

        auth::allow(
            &env,
            &fee_to_setter,
            &factory_address,
            "set_pair_stale_threshold",
            auth_args!(&env, fee_to_setter.clone(), pair_addr.clone(), 500u32),
        );
        client.set_pair_stale_threshold(&fee_to_setter, &pair_addr, &500u32);
        assert_emitted(
            &env,
            &factory_address,
            std::vec![(
                (Symbol::new(&env, "pair_stale_threshold_changed"), pair_addr.clone())
                    .into_val(&env),
                event_data(
                    &env,
                    &[
                        ("setter", fee_to_setter.clone().into_val(&env)),
                        ("threshold", 500u32.into_val(&env)),
                    ],
                ),
            )],
        );
        auth::assert_authorized(
            &env,
            &fee_to_setter,
            &factory_address,
            "set_pair_stale_threshold",
            auth_args!(&env, fee_to_setter.clone(), pair_addr.clone(), 500u32),
        );

        let stranger = Address::generate(&env);
        auth::allow(
            &env,
            &stranger,
            &factory_address,
            "set_pair_stale_threshold",
            auth_args!(&env, stranger.clone(), pair_addr.clone(), 500u32),
        );
        let res = client.try_set_pair_stale_threshold(&stranger, &pair_addr, &500u32);
        assert_eq!(res, Err(Ok(FactoryError::Unauthorized)));

        auth::allow_nothing(&env);
        assert!(client.try_set_pair_stale_threshold(&fee_to_setter, &pair_addr, &500u32).is_err());
    }

    #[test]
    fn test_deposit_protocol_fee_emits_exact_collection_event() {
        let (env, client, token_a, token_b, factory_address, fee_to_setter, _) = setup_env();
        let pair_addr = client.create_pair(&token_a, &token_b);
        let fee_recipient = Address::generate(&env);
        client.set_fee_to(&fee_to_setter, &Some(fee_recipient), &10u32);

        let token = Address::generate(&env);
        client.deposit_protocol_fee(&pair_addr, &token, &25i128);
        assert_emitted(
            &env,
            &factory_address,
            std::vec![(
                (Symbol::new(&env, "protocol_fee_collected"), token.clone()).into_val(&env),
                event_data(&env, &[("amount", 25i128.into_val(&env))]),
            )],
        );
        assert_eq!(client.get_protocol_fee_balance(&token), 25i128);
    }

    #[test]
    fn test_direct_call_to_pair_setters_from_non_factory_fails() {
        let (env, client, token_a, token_b, _, _, _) = setup_env();
        let pair_addr = client.create_pair(&token_a, &token_b);
        let pair_client = PairClient::new(&env, &pair_addr);

        let stranger = Address::generate(&env);

        auth::allow(&env, &stranger, &pair_addr, "set_lp_token_paused", auth_args!(&env, true));
        let lp_res = pair_client.try_set_lp_token_paused(&true);
        assert!(lp_res.is_err());

        auth::allow(&env, &stranger, &pair_addr, "set_stale_threshold", auth_args!(&env, 500u32));
        let threshold_res = pair_client.try_set_stale_threshold(&500u32);
        assert!(threshold_res.is_err());
    }

    // ── Deterministic pair-address derivation (Issue #383) ───────────────────

    #[test]
    fn test_get_pair_address_matches_created_pair() {
        let (_env, client, token_a, token_b, _, _, _) = setup_env();

        let pair_addr = client.create_pair(&token_a, &token_b);

        // The view must derive the same address create_pair deployed.
        let predicted = client.get_pair_address(&token_a, &token_b);
        assert_eq!(predicted, pair_addr);
    }

    #[test]
    fn test_get_pair_address_reverse_order_matches() {
        let (_env, client, token_a, token_b, _, _, _) = setup_env();

        let pair_addr = client.create_pair(&token_a, &token_b);

        // Reversed arguments canonicalise to the same salt, hence the same
        // address — mirroring create_pair's sort.
        let predicted_reverse = client.get_pair_address(&token_b, &token_a);
        assert_eq!(predicted_reverse, pair_addr);
    }

    #[test]
    fn test_get_pair_address_identical_tokens_fails() {
        let (_env, client, token_a, _token_b, _, _, _) = setup_env();

        let result = client.try_get_pair_address(&token_a, &token_a);
        assert!(result.is_err());
    }

    #[test]
    fn test_get_pair_address_distinct_across_multiple_pairs() {
        let (env, client, token_a, token_b, _, _, _) = setup_env();

        let token_c = Address::generate(&env);
        let _token_d = Address::generate(&env);

        // Predict before creating — discovery without create_pair.
        let predicted_ab = client.get_pair_address(&token_a, &token_b);
        let predicted_ac = client.get_pair_address(&token_a, &token_c);
        let predicted_bc = client.get_pair_address(&token_b, &token_c);

        assert_ne!(predicted_ab, predicted_ac);
        assert_ne!(predicted_ab, predicted_bc);
        assert_ne!(predicted_ac, predicted_bc);

        // Every prediction matches the address create_pair actually deploys.
        assert_eq!(client.create_pair(&token_a, &token_b), predicted_ab);
        assert_eq!(client.create_pair(&token_a, &token_c), predicted_ac);
        assert_eq!(client.create_pair(&token_b, &token_c), predicted_bc);

        // The canonical order of the arguments must not matter.
        assert_eq!(client.get_pair_address(&token_b, &token_a), predicted_ab);
        assert_eq!(client.get_pair_address(&token_c, &token_a), predicted_ac);
        assert_eq!(client.get_pair_address(&token_c, &token_b), predicted_bc);
    }

    // ── Protocol version view (Issue #383) ───────────────────────────────────

    #[test]
    fn test_protocol_version_matches_shared_constant_after_init() {
        let (_env, client, _, _, _, _, _) = setup_env();

        assert_eq!(client.try_protocol_version(), Ok(Ok(coralswap_shared::PROTOCOL_VERSION)));
    }

    #[test]
    fn test_every_state_changing_factory_entrypoint_emits_an_event() {
        let (
            env,
            client,
            token_a,
            token_b,
            factory,
            setter,
            signers,
            pair_wasm_hash,
            lp_token_wasm_hash,
        ) = setup_env_uninitialized();
        client.initialize(
            &signers,
            &pair_wasm_hash,
            &pair_wasm_hash,
            &lp_token_wasm_hash,
            &setter,
        );
        assert_factory_event_emitted(&env, &factory, "initialize", "initialized");

        let pair = client.create_pair(&token_a, &token_b);
        assert_factory_event_emitted(&env, &factory, "create_pair", "pair_created");

        client.pause(&signers);
        assert_factory_event_emitted(&env, &factory, "pause", "paused");
        client.unpause(&signers);
        assert_factory_event_emitted(&env, &factory, "unpause", "unpaused");
        client.resume(&signers);
        assert_factory_event_emitted(&env, &factory, "resume", "unpaused");
        client.sync();
        assert_factory_event_emitted(&env, &factory, "sync", "sync");

        client.freeze_pair(&Vec::from_array(&env, [setter.clone()]), &pair);
        assert_factory_event_emitted(&env, &factory, "freeze_pair", "pair_frozen_event");
        client.unfreeze_pair(&signers, &pair);
        assert_factory_event_emitted(&env, &factory, "unfreeze_pair", "pair_unfrozen_event");

        let fee_recipient = Address::generate(&env);
        client.set_fee_to(&setter, &Some(fee_recipient.clone()), &10u32);
        assert_factory_event_emitted(&env, &factory, "set_fee_to", "fee_to_set");
        client.set_fee_config(&setter, &Some(fee_recipient), &15u32);
        assert_factory_event_emitted(&env, &factory, "set_fee_config", "fee_to_set");

        let new_setter = signers.get(1).unwrap();
        client.set_fee_to_setter(&setter, &new_setter);
        assert_factory_event_emitted(&env, &factory, "set_fee_to_setter", "fee_to_setter_changed");
        client.set_pair_fee(&new_setter, &pair, &5u32);
        assert_factory_event_emitted(&env, &factory, "set_pair_fee", "pair_fee_override_set");
        client.set_pair_lp_token_paused(&new_setter, &pair, &true);
        assert_factory_event_emitted(
            &env,
            &factory,
            "set_pair_lp_token_paused",
            "pair_lp_token_pause_changed",
        );
        client.set_pair_stale_threshold(&new_setter, &pair, &500u32);
        assert_factory_event_emitted(
            &env,
            &factory,
            "set_pair_stale_threshold",
            "pair_stale_threshold_changed",
        );

        let token = Address::generate(&env);
        client.deposit_protocol_fee(&pair, &token, &1i128);
        assert_factory_event_emitted(
            &env,
            &factory,
            "deposit_protocol_fee",
            "protocol_fee_collected",
        );

        let quorum = Vec::from_array(&env, [signers.get(0).unwrap(), signers.get(1).unwrap()]);
        let pair_hash = client.get_pair_wasm_hash();
        client.propose_upgrade(&quorum, &pair_hash);
        assert_factory_event_emitted(&env, &factory, "propose_upgrade", "upgrade_proposed");
        client.cancel_upgrade(&quorum);
        assert_factory_event_emitted(&env, &factory, "cancel_upgrade", "upgrade_cancelled");

        let target = env.register(super::proposal::TargetContract, ());
        let proposal_id = client.create_proposal(
            &quorum,
            &target,
            &Symbol::new(&env, "ping"),
            &Vec::new(&env),
        );
        assert_factory_event_emitted(&env, &factory, "create_proposal", "proposal_created");
        client.queue_proposal(&proposal_id);
        assert_factory_event_emitted(&env, &factory, "queue_proposal", "proposal_queued");
        let queued_at = env.ledger().sequence();
        env.ledger()
            .set_sequence_number(queued_at + crate::proposal::PROPOSAL_DELAY_LEDGERS);
        client.execute_proposal(&proposal_id);
        assert_factory_event_emitted(&env, &factory, "execute_proposal", "proposal_executed");

        let factory_wasm = load_wasm("coralswap_factory.wasm");
        let factory_hash =
            env.deployer().upload_contract_wasm(Bytes::from_slice(&env, &factory_wasm));
        client.propose_upgrade(&quorum, &factory_hash);
        let proposed_at = env.ledger().sequence();
        env.ledger().set_sequence_number(proposed_at + crate::upgrade::UPGRADE_DELAY_LEDGERS);
        client.execute_upgrade();
        assert_factory_event_emitted(&env, &factory, "execute_upgrade", "upgrade_executed");
    }
}
