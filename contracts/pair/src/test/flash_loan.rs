#![cfg(test)]

use coralswap_malicious_flash_receiver::MaliciousFlashReceiver;
use coralswap_mock_flash_receiver::{MockFlashReceiver, MockFlashReceiverClient};

use crate::{errors::PairError, Pair, PairClient};
use soroban_sdk::token::{StellarAssetClient, TokenClient};
use soroban_sdk::xdr::{FromXdr, ToXdr};
use soroban_sdk::{testutils::Address as _, Address, Bytes, Env, Symbol};

fn create_token_contract<'a>(
    e: &Env,
    admin: &Address,
) -> (Address, StellarAssetClient<'a>, TokenClient<'a>) {
    let contract_id = e.register_stellar_asset_contract_v2(admin.clone()).address();
    (
        contract_id.clone(),
        StellarAssetClient::new(e, &contract_id),
        TokenClient::new(e, &contract_id),
    )
}

fn create_pair_contract<'a>(e: &Env) -> (Address, PairClient<'a>) {
    let contract_id = e.register(Pair, ());
    (contract_id.clone(), PairClient::new(e, &contract_id))
}

fn register_honest_receiver(e: &Env) -> Address {
    e.register(MockFlashReceiver, ())
}

fn register_malicious_receiver(e: &Env) -> Address {
    e.register(MaliciousFlashReceiver, ())
}

struct Setup<'a> {
    env: Env,
    token_a_admin: StellarAssetClient<'a>,
    token_b_admin: StellarAssetClient<'a>,
    pair: Address,
    pair_client: PairClient<'a>,
    honest_receiver: Address,
    malicious_receiver: Address,
}

impl<'a> Setup<'a> {
    fn new() -> Self {
        let env = Env::default();
        // BLANKET MOCK (issue #314): this fixture's purpose is flash-loan
        // math and reentrancy, not authorization. A full tree cannot be built
        // here because the pair is the LP token's admin and `mock_auths` would
        // overwrite the pair contract with its mock checker. The guards
        // themselves are covered by `test::auth_matrix`.
        env.mock_all_auths();

        let admin = Address::generate(&env);

        let (token_a, token_a_admin, _) = create_token_contract(&env, &admin);
        let (token_b, token_b_admin, _) = create_token_contract(&env, &admin);

        let (token_a, token_a_admin, token_b, token_b_admin) = if token_a < token_b {
            (token_a, token_a_admin, token_b, token_b_admin)
        } else {
            (token_b, token_b_admin, token_a, token_a_admin)
        };

        let (pair, pair_client) = create_pair_contract(&env);
        let honest_receiver = register_honest_receiver(&env);
        let malicious_receiver = register_malicious_receiver(&env);

        let factory = Address::generate(&env);
        let lp_token = Address::generate(&env);

        pair_client.initialize(&factory, &token_a, &token_b, &lp_token);

        Setup {
            env,
            token_a_admin,
            token_b_admin,
            pair,
            pair_client,
            honest_receiver,
            malicious_receiver,
        }
    }

    fn fund_pool(&self, amount: i128) {
        self.token_a_admin.mint(&self.pair, &amount);
        self.token_b_admin.mint(&self.pair, &amount);
        self.pair_client.sync();
    }
}

fn is_reentrancy_error(
    result: Result<
        Result<(), soroban_sdk::ConversionError>,
        Result<PairError, soroban_sdk::InvokeError>,
    >,
) -> bool {
    match result {
        Err(_) => true,
        Ok(Err(_)) => true,
        Ok(Ok(())) => false,
    }
}

// Scenario C — honest receiver repays principal + fee (regression baseline)
#[test]
fn flash_loan_honest_receiver_repays() {
    let setup = Setup::new();
    let initial_reserve = 1_000_000_i128;
    setup.fund_pool(initial_reserve);

    let loan_amount = 10_000_i128;
    let fee = crate::flash_loan::compute_flash_fee(loan_amount, 30).unwrap();

    setup.token_a_admin.mint(&setup.honest_receiver, &fee);

    let repay_action = Bytes::from_slice(&setup.env, b"repay");
    setup.pair_client.flash_loan(&setup.honest_receiver, &loan_amount, &0, &repay_action);

    let (res_a, res_b, _) = setup.pair_client.get_reserves();
    assert_eq!(res_a, initial_reserve + fee);
    assert_eq!(res_b, initial_reserve);
}

// Scenario C3 — receiver repays MORE than principal + fee (overpayment path).
// The surplus is accepted and credited to the pool: `execute_flash_loan` sets
// the reserves to the post-callback balances, so an overpayment grows `k` and
// accrues to LPs instead of being refunded or reverted.
#[test]
fn flash_loan_overpayment_is_credited_to_pool() {
    let setup = Setup::new();
    let initial_reserve = 1_000_000_i128;
    setup.fund_pool(initial_reserve);

    let loan_amount = 10_000_i128;
    let fee = crate::flash_loan::compute_flash_fee(loan_amount, 30).unwrap();
    // The `overpay` plan donates the principal a second time.
    let surplus = loan_amount;
    setup.token_a_admin.mint(&setup.honest_receiver, &(loan_amount + fee + surplus));

    let overpay_action = Bytes::from_slice(&setup.env, b"overpay");
    setup.pair_client.flash_loan(&setup.honest_receiver, &loan_amount, &0, &overpay_action);

    let (res_a, res_b, _) = setup.pair_client.get_reserves();
    assert_eq!(res_a, initial_reserve + fee + surplus);
    assert_eq!(res_b, initial_reserve);
}

// Scenario C4 — dual-token overpayment: the surplus of *both* borrowed tokens
// is credited, and the k-invariant (which only ever grows here) still holds.
#[test]
fn flash_loan_dual_overpayment_is_credited_to_pool() {
    let setup = Setup::new();
    let initial_reserve = 1_000_000_i128;
    setup.fund_pool(initial_reserve);

    let loan_a = 10_000_i128;
    let loan_b = 4_000_i128;
    let fee_a = crate::flash_loan::compute_flash_fee(loan_a, 30).unwrap();
    let fee_b = crate::flash_loan::compute_flash_fee(loan_b, 30).unwrap();
    // The `overpay` plan donates the borrowed principal a second time.
    setup.token_a_admin.mint(&setup.honest_receiver, &(loan_a + fee_a + loan_a));
    setup.token_b_admin.mint(&setup.honest_receiver, &(loan_b + fee_b + loan_b));

    let overpay_action = Bytes::from_slice(&setup.env, b"overpay");
    setup.pair_client.flash_loan(&setup.honest_receiver, &loan_a, &loan_b, &overpay_action);

    let (res_a, res_b, _) = setup.pair_client.get_reserves();
    assert_eq!(res_a, initial_reserve + fee_a + loan_a);
    assert_eq!(res_b, initial_reserve + fee_b + loan_b);
    assert!(res_a * res_b > initial_reserve * initial_reserve);
}

// Scenario D — receiver repays LESS than principal + fee (underpayment path).
// A single stroop short of the required fee must abort the whole loan with
// `FlashLoanNotRepaid`; the host discards the frame, so the pool keeps both its
// principal and its reserves and the reentrancy guard is never left locked.
#[test]
fn flash_loan_underpayment_reverts_with_flash_loan_not_repaid() {
    let setup = Setup::new();
    setup.fund_pool(1_000_000);
    let (reserve_a_before, reserve_b_before, _) = setup.pair_client.get_reserves();

    let loan_amount = 10_000_i128;
    let fee = crate::flash_loan::compute_flash_fee(loan_amount, 30).unwrap();
    // The `underpay` plan repays one stroop less than `amount + fee`.
    setup.token_a_admin.mint(&setup.honest_receiver, &(loan_amount + fee - 1));

    let underpay_action = Bytes::from_slice(&setup.env, b"underpay");
    let result = setup.pair_client.try_flash_loan(
        &setup.honest_receiver,
        &loan_amount,
        &0,
        &underpay_action,
    );

    match result {
        Err(Ok(PairError::FlashLoanNotRepaid)) => {}
        other => panic!("expected FlashLoanNotRepaid, got {:?}", other),
    }

    // A short repayment is rolled back entirely — the pool is made whole.
    let (reserve_a_after, reserve_b_after, _) = setup.pair_client.get_reserves();
    assert_eq!(reserve_a_after, reserve_a_before);
    assert_eq!(reserve_b_after, reserve_b_before);

    // The guard must be released; an honest loan still works afterwards
    let fee = crate::flash_loan::compute_flash_fee(1_000, 30).unwrap();
    setup.token_a_admin.mint(&setup.honest_receiver, &(1_000 + fee));
    let repay_action = Bytes::from_slice(&setup.env, b"repay");
    assert_eq!(
        setup.pair_client.try_flash_loan(&setup.honest_receiver, &1_000, &0, &repay_action),
        Ok(Ok(()))
    );
}

// Scenario A — malicious receiver calls pair::swap() during flash callback
#[test]
fn flash_loan_reentrancy_swap_attack_reverts() {
    let setup = Setup::new();
    setup.fund_pool(1_000_000);

    let attack = Bytes::from_slice(&setup.env, b"attack_swap");
    let result = setup.pair_client.try_flash_loan(&setup.malicious_receiver, &10_000, &0, &attack);

    assert!(
        is_reentrancy_error(result),
        "swap re-entry during flash callback must revert with Locked or equivalent"
    );
}

// Scenario B — malicious receiver nests flash_loan() during callback
#[test]
fn flash_loan_reentrancy_nested_flash_attack_reverts() {
    let setup = Setup::new();
    setup.fund_pool(1_000_000);

    let attack = Bytes::from_slice(&setup.env, b"attack_flash");
    let result = setup.pair_client.try_flash_loan(&setup.malicious_receiver, &10_000, &0, &attack);

    assert!(is_reentrancy_error(result), "nested flash_loan during callback must revert cleanly");
}

// Scenario C2 — receiver's callback reverts on its own; the pair must
// propagate the failure instead of treating the callback as successful
#[test]
fn flash_loan_failing_callback_reverts_with_flash_callback_failed() {
    let setup = Setup::new();
    setup.fund_pool(1_000_000);
    let (reserve_a_before, reserve_b_before, _) = setup.pair_client.get_reserves();

    let attack = Bytes::from_slice(&setup.env, b"attack_fail");
    let result = setup.pair_client.try_flash_loan(&setup.malicious_receiver, &10_000, &0, &attack);

    match result {
        Err(Ok(PairError::FlashCallbackFailed)) => {}
        other => panic!("expected FlashCallbackFailed, got {:?}", other),
    }

    // Reserves must be untouched: a failed callback is not a repaid loan
    let (reserve_a_after, reserve_b_after, _) = setup.pair_client.get_reserves();
    assert_eq!(reserve_a_after, reserve_a_before);
    assert_eq!(reserve_b_after, reserve_b_before);

    // The guard must be released; an honest loan still works afterwards
    let fee = crate::flash_loan::compute_flash_fee(1_000, 30).unwrap();
    setup.token_a_admin.mint(&setup.honest_receiver, &(1_000 + fee));
    let repay_action = Bytes::from_slice(&setup.env, b"repay");
    assert_eq!(
        setup.pair_client.try_flash_loan(&setup.honest_receiver, &1_000, &0, &repay_action),
        Ok(Ok(()))
    );
}

#[test]
fn test_compute_flash_fee_overflow_returns_error() {
    let result = crate::flash_loan::compute_flash_fee(i128::MAX, 30);
    assert_eq!(result, Err(PairError::FeeOverflow));
}

#[test]
fn test_compute_flash_fee_normal_amount() {
    let result = crate::flash_loan::compute_flash_fee(10_000, 30);
    assert!(result.is_ok());
    assert!(result.unwrap() > 0);
}

#[test]
fn test_compute_flash_fee_cap_boundary_valid() {
    let result = crate::flash_loan::compute_flash_fee(10_000, 10_000);
    assert!(result.is_ok());
    assert_eq!(result.unwrap(), 10_000);
}

#[test]
fn test_compute_flash_fee_cap_boundary_invalid() {
    let result = crate::flash_loan::compute_flash_fee(10_000, 10_001);
    assert_eq!(result, Err(PairError::FlashLoanFeeTooHigh));
}

#[test]
fn test_compute_flash_fee_excessive_fee() {
    let result = crate::flash_loan::compute_flash_fee(10_000, 15_000);
    assert_eq!(result, Err(PairError::FlashLoanFeeTooHigh));
}

#[test]
fn test_flash_loan_zero_amount_clean_noop() {
    let setup = Setup::new();
    setup.fund_pool(100_000);

    let (res_a_before, res_b_before, _) = setup.pair_client.get_reserves();

    // Using malicious_receiver whose callback would attempt an unauthorized attack if invoked.
    // Since amount is (0, 0), the callback is never invoked and returns Ok(()).
    let attack = Bytes::from_slice(&setup.env, b"swap");
    let result = setup.pair_client.try_flash_loan(&setup.malicious_receiver, &0, &0, &attack);
    assert_eq!(result, Ok(Ok(())));

    // Reserves remain unchanged.
    let (res_a_after, res_b_after, _) = setup.pair_client.get_reserves();
    assert_eq!(res_a_before, res_a_after);
    assert_eq!(res_b_before, res_b_after);
}

#[test]
fn test_flash_loan_zero_amount_fails_if_payload_too_large() {
    let setup = Setup::new();
    let mut large_bytes = [0u8; 257];
    large_bytes[0] = 1;
    let large_data = Bytes::from_slice(&setup.env, &large_bytes);

    let result = setup.pair_client.try_flash_loan(&setup.honest_receiver, &0, &0, &large_data);
    assert_eq!(result, Err(Ok(PairError::FlashPayloadTooLarge)));
}

#[test]
fn test_flash_loan_zero_amount_fails_if_uninitialized() {
    let env = Env::default();
    let (_pair_id, pair_client) = create_pair_contract(&env);
    let receiver = Address::generate(&env);

    let result = pair_client.try_flash_loan(&receiver, &0, &0, &Bytes::new(&env));
    assert_eq!(result, Err(Ok(PairError::NotInitialized)));
}

#[test]
fn test_flash_loan_negative_amount_fails() {
    let setup = Setup::new();
    setup.fund_pool(100_000);
    let data = Bytes::new(&setup.env);

    let result_neg_a = setup.pair_client.try_flash_loan(&setup.honest_receiver, &-1, &0, &data);
    assert_eq!(result_neg_a, Err(Ok(PairError::InsufficientInputAmount)));

    let result_neg_b = setup.pair_client.try_flash_loan(&setup.honest_receiver, &0, &-1, &data);
    assert_eq!(result_neg_b, Err(Ok(PairError::InsufficientInputAmount)));
}

// ── Zero-fee semantics (0-bps pools) ────────────────────────────────────────

#[test]
fn compute_flash_fee_zero_bps_quotes_zero() {
    assert_eq!(crate::flash_loan::compute_flash_fee(1, 0), Ok(0));
    assert_eq!(crate::flash_loan::compute_flash_fee(1_000_000, 0), Ok(0));
    assert_eq!(crate::flash_loan::compute_flash_fee(i128::MAX, 0), Ok(0));
}

#[test]
fn compute_flash_fee_nonzero_bps_applies_floor_and_one_stroop_minimum() {
    // 1 bps is below the 5 bps floor → floor applies.
    assert_eq!(crate::flash_loan::compute_flash_fee(1_000_000, 1), Ok(500));
    // Rounds to zero at the floor rate → 1-stroop minimum applies.
    assert_eq!(crate::flash_loan::compute_flash_fee(1, 1), Ok(1));
    assert_eq!(crate::flash_loan::compute_flash_fee(1, 30), Ok(1));
    // Above the floor → pool rate applies.
    assert_eq!(crate::flash_loan::compute_flash_fee(1_000_000, 30), Ok(3_000));
}

#[test]
fn compute_flash_fee_rejects_fee_above_100_percent() {
    assert_eq!(
        crate::flash_loan::compute_flash_fee(1_000, 10_001),
        Err(PairError::FlashLoanFeeTooHigh)
    );
}

// ============================================================================
// Payload boundary sizes (issue #326)
// ============================================================================
//
// Documented behaviour, pinned by the tests below:
//
// * `data` is an opaque byte string. The pair never parses it; it only checks
//   its length, in BYTES (not characters), before anything else happens.
// * `data.len() <= MAX_PAYLOAD_SIZE` (256) is accepted, including the empty
//   payload. The callback receives exactly the bytes that were passed.
// * `data.len() > MAX_PAYLOAD_SIZE` fails with `FlashPayloadTooLarge`, before
//   any token moves and before the callback runs.
// * A failing callback fails the whole loan with `FlashCallbackFailed` at every
//   payload size, and leaves reserves untouched.

const MAX_PAYLOAD: usize = 256;
const LOAN: i128 = 10_000;

/// Borrows `LOAN` of token A with `payload`, using a receiver that repays
/// whatever the payload is. Returns the setup, the receiver client and the
/// result of the loan.
fn borrow_with_payload<'a>(
    payload: &[u8],
) -> (Setup<'a>, MockFlashReceiverClient<'a>, Result<(), PairError>, i128) {
    let setup = Setup::new();
    setup.fund_pool(1_000_000);
    let receiver = MockFlashReceiverClient::new(&setup.env, &setup.honest_receiver);
    receiver.set_repay_any(&true);

    let fee = crate::flash_loan::compute_flash_fee(LOAN, 30).unwrap();
    setup.token_a_admin.mint(&setup.honest_receiver, &fee);

    let data = Bytes::from_slice(&setup.env, payload);
    let result = match setup.pair_client.try_flash_loan(&setup.honest_receiver, &LOAN, &0, &data) {
        Ok(Ok(())) => Ok(()),
        Err(Ok(e)) => Err(e),
        other => panic!("unexpected flash_loan outcome: {:?}", other),
    };
    (setup, receiver, result, fee)
}

fn assert_loan_accepted(payload: &[u8]) {
    let (setup, receiver, result, fee) = borrow_with_payload(payload);
    assert_eq!(result, Ok(()), "a {}-byte payload must be accepted", payload.len());
    assert_eq!(receiver.calls(), 1, "the callback must run exactly once");
    assert_eq!(
        receiver.last_data(),
        Some(Bytes::from_slice(&setup.env, payload)),
        "the callback must receive the payload byte for byte"
    );
    let (res_a, res_b, _) = setup.pair_client.get_reserves();
    assert_eq!(res_a, 1_000_000 + fee, "the fee is credited to the pool");
    assert_eq!(res_b, 1_000_000);
}

fn assert_loan_rejected_as_too_large(payload: &[u8]) {
    let (setup, receiver, result, _) = borrow_with_payload(payload);
    assert_eq!(
        result,
        Err(PairError::FlashPayloadTooLarge),
        "a {}-byte payload must be rejected",
        payload.len()
    );
    assert_eq!(receiver.calls(), 0, "the callback must not run for a rejected payload");
    let (res_a, res_b, _) = setup.pair_client.get_reserves();
    assert_eq!((res_a, res_b), (1_000_000, 1_000_000), "reserves must be untouched");
}

#[test]
fn flash_payload_empty_is_accepted_and_reaches_callback() {
    assert_loan_accepted(&[]);
}

#[test]
fn flash_payload_one_byte_is_accepted() {
    assert_loan_accepted(&[0x01]);
}

#[test]
fn flash_payload_one_below_max_is_accepted() {
    assert_loan_accepted(&[0xAB; MAX_PAYLOAD - 1]);
}

#[test]
fn flash_payload_exactly_max_is_accepted() {
    assert_loan_accepted(&[0xCD; MAX_PAYLOAD]);
}

#[test]
fn flash_payload_one_over_max_is_rejected() {
    assert_loan_rejected_as_too_large(&[0xEF; MAX_PAYLOAD + 1]);
}

#[test]
fn flash_payload_far_over_max_is_rejected() {
    assert_loan_rejected_as_too_large(&[0x11; 4096]);
}

#[test]
fn flash_payload_limit_counts_bytes_not_characters() {
    // "é" is 2 bytes: 128 of them are exactly 256 bytes (accepted) ...
    assert_loan_accepted("é".repeat(128).as_bytes());
    // ... and one more ASCII character makes it 257 bytes (rejected), although
    // that is only 129 characters.
    let mut over = "é".repeat(128);
    over.push('a');
    assert_loan_rejected_as_too_large(over.as_bytes());
}

#[test]
fn flash_payload_multibyte_unicode_is_delivered_unchanged() {
    // 4-byte emoji, CJK (3 bytes) and a combining mark in one payload.
    let text = "flash 🚀 借入 e\u{301}";
    assert!(text.len() > text.chars().count(), "the sample must be multi-byte");
    assert_loan_accepted(text.as_bytes());

    // 64 four-byte emoji = 256 bytes is the limit; 65 of them is 260 bytes even
    // though it is only 65 characters, far below 256.
    assert_loan_accepted("🚀".repeat(64).as_bytes());
    assert_loan_rejected_as_too_large("🚀".repeat(65).as_bytes());
}

#[test]
fn flash_payload_valid_xdr_is_delivered_unchanged_and_decodable() {
    let setup = Setup::new();
    setup.fund_pool(1_000_000);
    let receiver = MockFlashReceiverClient::new(&setup.env, &setup.honest_receiver);
    receiver.set_repay_any(&true);
    let fee = crate::flash_loan::compute_flash_fee(LOAN, 30).unwrap();
    setup.token_a_admin.mint(&setup.honest_receiver, &fee);

    let encoded: Bytes = (Symbol::new(&setup.env, "rebalance"), 42u64).to_xdr(&setup.env);
    assert!(encoded.len() <= MAX_PAYLOAD as u32);
    setup.pair_client.flash_loan(&setup.honest_receiver, &LOAN, &0, &encoded);

    let seen = receiver.last_data().expect("the callback must have run");
    assert_eq!(seen, encoded);
    // What the callback saw is still decodable by the receiver.
    let decoded = <(Symbol, u64)>::from_xdr(&setup.env, &seen).unwrap();
    assert_eq!(decoded, (Symbol::new(&setup.env, "rebalance"), 42u64));
}

#[test]
fn flash_payload_arbitrary_non_xdr_bytes_are_not_interpreted() {
    // Bytes that are not valid XDR (and not valid UTF-8) must neither be
    // rejected nor parsed by the pair; the receiver gets them verbatim.
    let junk: [u8; 64] = core::array::from_fn(|i| 0xFF - (i as u8 % 7));
    assert!(core::str::from_utf8(&junk).is_err());
    assert_loan_accepted(&junk);
}

#[test]
fn flash_payload_failing_callback_propagates_at_every_boundary() {
    for size in [0usize, 1, MAX_PAYLOAD - 1, MAX_PAYLOAD] {
        let setup = Setup::new();
        setup.fund_pool(1_000_000);
        let receiver = MockFlashReceiverClient::new(&setup.env, &setup.honest_receiver);
        receiver.set_fail(&true);

        let data = Bytes::from_slice(&setup.env, &std::vec![0x5Au8; size]);
        let result = setup.pair_client.try_flash_loan(&setup.honest_receiver, &LOAN, &0, &data);
        assert_eq!(
            result,
            Err(Ok(PairError::FlashCallbackFailed)),
            "a failing callback must fail a {}-byte loan",
            size
        );
        let (res_a, res_b, _) = setup.pair_client.get_reserves();
        assert_eq!((res_a, res_b), (1_000_000, 1_000_000), "size {}: reserves untouched", size);
    }
}

#[test]
fn flash_payload_exactly_max_with_zero_amount_is_a_noop_without_callback() {
    let setup = Setup::new();
    setup.fund_pool(100_000);
    let receiver = MockFlashReceiverClient::new(&setup.env, &setup.honest_receiver);
    let data = Bytes::from_slice(&setup.env, &[0x77u8; MAX_PAYLOAD]);
    assert_eq!(
        setup.pair_client.try_flash_loan(&setup.honest_receiver, &0, &0, &data),
        Ok(Ok(()))
    );
    assert_eq!(receiver.calls(), 0, "a zero-amount loan never invokes the callback");
}

#[test]
fn flash_payload_rejection_does_not_take_the_reentrancy_lock() {
    // An oversize payload is refused before the guard is taken, so the next
    // loan with a valid payload works.
    let setup = Setup::new();
    setup.fund_pool(1_000_000);
    let receiver = MockFlashReceiverClient::new(&setup.env, &setup.honest_receiver);
    receiver.set_repay_any(&true);
    let fee = crate::flash_loan::compute_flash_fee(LOAN, 30).unwrap();
    setup.token_a_admin.mint(&setup.honest_receiver, &fee);

    let big = Bytes::from_slice(&setup.env, &[0u8; MAX_PAYLOAD + 1]);
    assert_eq!(
        setup.pair_client.try_flash_loan(&setup.honest_receiver, &LOAN, &0, &big),
        Err(Ok(PairError::FlashPayloadTooLarge))
    );
    let ok = Bytes::from_slice(&setup.env, &[0u8; MAX_PAYLOAD]);
    assert_eq!(
        setup.pair_client.try_flash_loan(&setup.honest_receiver, &LOAN, &0, &ok),
        Ok(Ok(()))
    );
}
