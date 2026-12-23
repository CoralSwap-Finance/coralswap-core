#![no_std]

use coralswap_flash_receiver_interface::FlashReceiver;
use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, token::TokenClient, Address, Bytes, Env,
};

/// Storage keys for the optional test hooks (see [`MockFlashReceiver`]).
#[contracttype]
#[derive(Clone)]
enum Key {
    /// `true` => repay `amount + fee` for ANY payload, not just the tags.
    RepayAny,
    /// `true` => revert inside the callback.
    Fail,
    /// The payload seen by the most recent callback.
    LastData,
    /// How many times the callback has run.
    Calls,
}

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum MockReceiverError {
    CallbackFailed = 1,
}

/// Test-only flash-loan receiver covering every repayment shape the pair must
/// tolerate. `data` selects the repayment plan:
///
/// - `b"repay"`    — repay exactly `amount + fee` (baseline)
/// - `b"overpay"`  — repay `amount + fee + amount`, i.e. donate the borrowed
///   principal a second time on top of the required repayment
/// - `b"underpay"` — repay `amount + fee - 1`, a single stroop short of the fee
/// - `b"steal"`    — repay nothing, letting the pair's checks reject the loan
///
/// Any other payload repays nothing, so callers must pick one of the tags
/// above explicitly.
///
/// Optional hooks for payload-shape tests (all off by default, so the tag
/// behaviour above is unchanged):
///
/// - `set_repay_any(true)` — repay `amount + fee` whatever the payload is, so a
///   test can send arbitrary bytes (empty, boundary-sized, multi-byte text,
///   XDR) and still have a well-behaved borrower.
/// - `set_fail(true)` — revert inside the callback, whatever the payload.
/// - `last_data()` / `calls()` — what the pair actually handed to the callback.
#[contract]
pub struct MockFlashReceiver;

#[contractimpl]
impl FlashReceiver for MockFlashReceiver {
    fn on_flash_loan(
        env: Env,
        initiator: Address,
        token_a: Address,
        token_b: Address,
        amount_a: i128,
        amount_b: i128,
        fee_a: i128,
        fee_b: i128,
        data: Bytes,
    ) {
        // Record what the pair delivered, for payload-shape tests.
        let calls: u32 = env.storage().instance().get(&Key::Calls).unwrap_or(0);
        env.storage().instance().set(&Key::Calls, &(calls + 1));
        env.storage().instance().set(&Key::LastData, &data);

        if env.storage().instance().get(&Key::Fail).unwrap_or(false) {
            env.panic_with_error(MockReceiverError::CallbackFailed);
        }
        let repay_any: bool = env.storage().instance().get(&Key::RepayAny).unwrap_or(false);

        let repay_bytes = Bytes::from_slice(&env, b"repay");
        let overpay_bytes = Bytes::from_slice(&env, b"overpay");
        let underpay_bytes = Bytes::from_slice(&env, b"underpay");
        let steal_bytes = Bytes::from_slice(&env, b"steal");

        if data == steal_bytes {
            // Do nothing, let the Pair invariant check fail
            return;
        }

        if !repay_any && data != repay_bytes && data != overpay_bytes && data != underpay_bytes {
            return;
        }

        let overpaying = data == overpay_bytes;
        let underpaying = data == underpay_bytes;

        // Transfer the repayment back to the initiator (the pair contract).
        let contract_address = env.current_contract_address();

        if amount_a > 0 {
            let mut total_a = amount_a + fee_a;
            if overpaying {
                total_a += amount_a;
            } else if underpaying {
                total_a -= 1;
            }
            TokenClient::new(&env, &token_a).transfer(&contract_address, &initiator, &total_a);
        }
        if amount_b > 0 {
            let mut total_b = amount_b + fee_b;
            if overpaying {
                total_b += amount_b;
            } else if underpaying {
                total_b -= 1;
            }
            TokenClient::new(&env, &token_b).transfer(&contract_address, &initiator, &total_b);
        }
    }
}

#[contractimpl]
impl MockFlashReceiver {
    /// Repay `amount + fee` for any payload (default off).
    pub fn set_repay_any(env: Env, on: bool) {
        env.storage().instance().set(&Key::RepayAny, &on);
    }

    /// Revert inside the callback for any payload (default off).
    pub fn set_fail(env: Env, on: bool) {
        env.storage().instance().set(&Key::Fail, &on);
    }

    /// The payload the most recent callback received, if it ran at all.
    pub fn last_data(env: Env) -> Option<Bytes> {
        env.storage().instance().get(&Key::LastData)
    }

    /// Number of times the callback has run.
    pub fn calls(env: Env) -> u32 {
        env.storage().instance().get(&Key::Calls).unwrap_or(0)
    }
}
