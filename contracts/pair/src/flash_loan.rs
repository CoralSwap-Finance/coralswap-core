#![allow(dead_code)]

use soroban_sdk::{token::TokenClient, Address, Bytes, Env};

use coralswap_flash_receiver_interface::FlashReceiverClient;

use crate::{
    errors::PairError,
    events::PairEvents,
    reentrancy,
    storage::{
        get_fee_state, get_pair_state, get_protocol_fee_state, set_pair_state,
        set_protocol_fee_state,
    },
};

/// Minimum flash-loan fee in basis points (0.05%).
/// The effective fee is max(current_dynamic_fee_bps, FLASH_FEE_FLOOR_BPS) when
/// the pool charges fees; a 0-bps pool charges no flash fee at all.
const FLASH_FEE_FLOOR_BPS: u32 = 5;

/// Maximum allowed byte length for the `data` payload passed to the receiver.
const MAX_PAYLOAD_SIZE: u32 = 256;

/// Computes the flash-loan fee for `amount` stroops.
///
/// # Semantics
///
/// * **Fees configured (`current_fee_bps > 0`)** — the effective rate is the
///   higher of the pool's fee and the hardcoded floor
///   (`FLASH_FEE_FLOOR_BPS = 5`, i.e. 0.05%), so flash loans stay
///   revenue-positive for LPs during low-fee periods. A minimum of **1
///   stroop** is charged so rounding can never turn a fee-bearing loan into a
///   free one.
/// * **Fees disabled (`current_fee_bps == 0`)** — the pool is explicitly
///   configured as zero-fee (e.g. a promotion), so neither the bps floor nor
///   the 1-stroop minimum applies and the quoted fee is exactly `0`.
///
/// # Arguments
/// * `amount`          – Loan principal in stroops (must be > 0).
/// * `current_fee_bps` – Pool's current dynamic fee in basis points.
///
/// Returns `Err(PairError::FeeOverflow)` when the multiplication overflows
/// (i.e., the loan amount is astronomically large).  Callers must propagate
/// this error rather than proceeding with the loan.
pub fn compute_flash_fee(
    amount: i128,
    current_fee_bps: u32,
) -> Result<i128, crate::errors::PairError> {
    // Validate fee_bps does not exceed 10_000 (100%)
    if current_fee_bps > 10_000 {
        return Err(crate::errors::PairError::FlashLoanFeeTooHigh);
    }

    // A 0-bps pool is a deliberate zero-fee configuration: no floors apply.
    if current_fee_bps == 0 {
        return Ok(0);
    }

    let effective_bps = current_fee_bps.max(FLASH_FEE_FLOOR_BPS) as i128;
    let fee = amount
        .checked_mul(effective_bps)
        .map(|v| v / 10_000_i128)
        .ok_or(crate::errors::PairError::FeeOverflow)?;
    // Fee-bearing pools charge at least 1 stroop so rounding cannot zero it.
    Ok(fee.max(1))
}

/// Executes a dual-token flash loan with full invariant enforcement.
///
/// # Flow
/// 1. **Pre-flight checks** — payload size, amount signs, pair initialized,
///    amounts within reserves.
/// 2. **Reentrancy guard** — acquired before any token movement.
/// 3. **Transfer** — send `amount_a` / `amount_b` to `receiver`.
/// 4. **Callback** — call `receiver.on_flash_loan(...)`.  The receiver MUST
///    repay principal + fee before the callback returns.
/// 5. **Repayment check** — `new_balance >= old_reserve + fee` for each
///    borrowed token.  Repaying *more* than required is accepted: the surplus
///    is not refunded, it stays in the pool (see step 6), while repaying even
///    one stroop less than the fee aborts with `FlashLoanNotRepaid`.
/// 6. **Reserve update** — accrue the protocol share and set reserves to the
///    post-callback balances less accrued protocol fees.
/// 7. **k-invariant** — `post_k >= pre_k`; reverts on violation.
/// 8. **Persist + emit** — write updated state, publish event.
/// 9. **Release lock**.
///
/// # Errors
/// | Error                    | Condition                                          |
/// |--------------------------|---------------------------------------------------|
/// | `FlashPayloadTooLarge`   | `data.len() > MAX_PAYLOAD_SIZE` (256 bytes)       |
/// | `InsufficientInputAmount`| Either amount is negative                         |
/// | `NotInitialized`         | Pair storage not yet written by `initialize`       |
/// | `InsufficientLiquidity`  | Requested amount exceeds current reserves         |
/// | `Locked`                 | Reentrancy — another flash loan is in progress    |
/// | `FlashLoanNotRepaid`     | Post-callback balance < `old_reserve + fee`       |
/// | `InvalidK`               | Post-loan k-invariant is lower than pre-loan      |
/// | `Overflow`               | Arithmetic overflow computing k or required repay |
pub fn execute_flash_loan(
    env: &Env,
    receiver: &Address,
    amount_a: i128,
    amount_b: i128,
    data: &Bytes,
) -> Result<(), PairError> {
    // -----------------------------------------------------------------------
    // 1. Pre-flight checks (no state mutation)
    // -----------------------------------------------------------------------

    // Payload size guard — prevent large data from being used for DOS.
    if data.len() > MAX_PAYLOAD_SIZE {
        return Err(PairError::FlashPayloadTooLarge);
    }

    // Negative amounts are nonsensical.
    if amount_a < 0 || amount_b < 0 {
        return Err(PairError::InsufficientInputAmount);
    }

    // -----------------------------------------------------------------------
    // 2. Load state
    // -----------------------------------------------------------------------

    let mut state = get_pair_state(env).ok_or(PairError::NotInitialized)?;

    // Clean no-op edge: if both amounts are zero, return Ok(()) immediately.
    // No tokens are transferred, no callback is invoked, and no reentrancy lock is acquired.
    if amount_a == 0 && amount_b == 0 {
        return Ok(());
    }

    // Requested amounts must not exceed current reserves.
    if amount_a > state.reserve_a || amount_b > state.reserve_b {
        return Err(PairError::InsufficientLiquidity);
    }

    // Snapshot pre-loan constant-product invariant k = reserve_a * reserve_b.
    let pre_k = state.reserve_a.checked_mul(state.reserve_b).ok_or(PairError::Overflow)?;

    // -----------------------------------------------------------------------
    // 3. Reentrancy guard — RAII, released automatically on every exit path
    // -----------------------------------------------------------------------

    // `ReentrancyGuard::acquire` writes `locked = true` to instance storage
    // and returns a guard whose `Drop` impl unconditionally calls `release`.
    // This guarantees the lock is cleared whether the function returns `Ok`
    // or `Err` — including any error path below.
    let _guard = reentrancy::ReentrancyGuard::acquire(env)?;

    // -----------------------------------------------------------------------
    // 4. Fee calculation
    // -----------------------------------------------------------------------

    // Prefer the pool's configured baseline fee if it exceeds the flash floor.
    let pool_fee_bps =
        get_fee_state(env).map(|fs| fs.baseline_fee_bps).unwrap_or(FLASH_FEE_FLOOR_BPS);

    let fee_a = if amount_a > 0 { compute_flash_fee(amount_a, pool_fee_bps)? } else { 0 };
    let fee_b = if amount_b > 0 { compute_flash_fee(amount_b, pool_fee_bps)? } else { 0 };

    // -----------------------------------------------------------------------
    // 5. Transfer requested tokens to receiver
    // -----------------------------------------------------------------------

    let contract = env.current_contract_address();

    if amount_a > 0 {
        TokenClient::new(env, &state.token_a).transfer(&contract, receiver, &amount_a);
    }
    if amount_b > 0 {
        TokenClient::new(env, &state.token_b).transfer(&contract, receiver, &amount_b);
    }

    // -----------------------------------------------------------------------
    // 6. Invoke receiver callback
    // -----------------------------------------------------------------------

    // The receiver MUST repay `amount + fee` for each borrowed token before
    // `on_flash_loan` returns.  We pass the pair contract address as
    // `initiator` so the receiver knows the repayment destination.
    //
    // `try_on_flash_loan` returns a nested `Result`: the outer layer covers
    // invocation errors, the inner one carries the receiver's own error.
    // Both are propagated so that a callback failure halts execution before
    // the repayment balance check. This prevents a silently-failing callback
    // from being mistaken for a successful repayment via an out-of-band
    // token deposit.
    FlashReceiverClient::new(env, receiver)
        .try_on_flash_loan(
            &contract, // initiator = pair address (repayment destination)
            &state.token_a,
            &state.token_b,
            &amount_a,
            &amount_b,
            &fee_a,
            &fee_b,
            data,
        )
        .map_err(|_| PairError::FlashCallbackFailed)?
        .map_err(|_| PairError::FlashCallbackFailed)?;

    // -----------------------------------------------------------------------
    // 7. Repayment verification
    // -----------------------------------------------------------------------

    let mut protocol_fees = get_protocol_fee_state(env);
    let new_balance_a = TokenClient::new(env, &state.token_a)
        .balance(&contract)
        .checked_sub(protocol_fees.fee_a)
        .ok_or(PairError::Overflow)?;
    let new_balance_b = TokenClient::new(env, &state.token_b)
        .balance(&contract)
        .checked_sub(protocol_fees.fee_b)
        .ok_or(PairError::Overflow)?;

    // Each borrowed token's new balance must be >= old_reserve + fee.
    // Net effect: the pool gains exactly `fee` per token (or more).
    //
    // This is deliberately a FLOOR check (`>=`), not an equality: if the
    // receiver returns more than principal + fee, the surplus is accepted
    // and retained by the pool as a donation (issue #384). A refactor must
    // not start rejecting overpayments.
    if amount_a > 0 {
        let required_a = state.reserve_a.checked_add(fee_a).ok_or(PairError::Overflow)?;
        if new_balance_a < required_a {
            return Err(PairError::FlashLoanNotRepaid);
        }
    }
    if amount_b > 0 {
        let required_b = state.reserve_b.checked_add(fee_b).ok_or(PairError::Overflow)?;
        if new_balance_b < required_b {
            return Err(PairError::FlashLoanNotRepaid);
        }
    }

    // -----------------------------------------------------------------------
    // 8. Reserve update (Issue #351: sync to actual balances)
    // -----------------------------------------------------------------------

    // Reserves track the LP-owned balances, excluding accrued protocol fees.
    // An overpaid surplus is credited to the pool rather than refunded to the
    // receiver, net of the protocol share.
    //
    // This sync handles direct transfers made during the callback: if someone
    // donates tokens to the pair while the flash loan is in progress, those
    // tokens are captured in the balances above and become part of the pool's
    // reserves. Existing accrued fees are removed from the observed balances
    // so they cannot be mistaken for reserves or repayment.
    let protocol_fee_bps = crate::get_protocol_fee_bps(env, &state.factory);
    let protocol_fee_a = if fee_a > 0 && protocol_fee_bps > 0 {
        crate::fee_share(fee_a, protocol_fee_bps as i128, 10_000)?
    } else {
        0
    };
    let protocol_fee_b = if fee_b > 0 && protocol_fee_bps > 0 {
        crate::fee_share(fee_b, protocol_fee_bps as i128, 10_000)?
    } else {
        0
    };

    protocol_fees.fee_a =
        protocol_fees.fee_a.checked_add(protocol_fee_a).ok_or(PairError::Overflow)?;
    protocol_fees.fee_b =
        protocol_fees.fee_b.checked_add(protocol_fee_b).ok_or(PairError::Overflow)?;
    if protocol_fee_a > 0 || protocol_fee_b > 0 {
        set_protocol_fee_state(env, &protocol_fees);
    }

    state.reserve_a = new_balance_a.checked_sub(protocol_fee_a).ok_or(PairError::Overflow)?;
    state.reserve_b = new_balance_b.checked_sub(protocol_fee_b).ok_or(PairError::Overflow)?;

    // -----------------------------------------------------------------------
    // 9. k-invariant check
    // -----------------------------------------------------------------------

    // post_k must be >= pre_k; the fee income ensures this when repaid.
    let post_k = state.reserve_a.checked_mul(state.reserve_b).ok_or(PairError::Overflow)?;

    if post_k < pre_k {
        return Err(PairError::InvalidK);
    }

    state.k_last = post_k;

    // -----------------------------------------------------------------------
    // 10. Persist updated reserves and emit event
    // -----------------------------------------------------------------------

    set_pair_state(env, &state);

    PairEvents::flash_loan(env, receiver, amount_a, amount_b, fee_a, fee_b, pool_fee_bps);

    // -----------------------------------------------------------------------
    // 11. Reentrancy lock released automatically when `_guard` is dropped
    // -----------------------------------------------------------------------

    Ok(())
}
