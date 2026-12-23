use crate::errors::FactoryError;
use crate::storage::{self, PendingUpgrade};
use soroban_sdk::{BytesN, Env};

/// 72 hours expressed in ledgers, assuming a ~5-second ledger close time.
/// 72 * 3600 / 5 = 51_840 ledgers.
pub const UPGRADE_DELAY_LEDGERS: u32 = 51_840;

/// Seven days after the delay expires, the proposal can no longer be executed.
/// 7 * 24 * 3600 / 5 = 120_960 ledgers.
pub const UPGRADE_GRACE_LEDGERS: u32 = 120_960;

fn eta(proposed_at_ledger: u32) -> u32 {
    proposed_at_ledger.saturating_add(UPGRADE_DELAY_LEDGERS)
}

fn expires_at(proposed_at_ledger: u32) -> u32 {
    eta(proposed_at_ledger).saturating_add(UPGRADE_GRACE_LEDGERS)
}

/// Returns the pending proposal and its execution window:
/// `(new_wasm_hash, proposed_at_ledger, eta, expires_at)`.
pub fn get_pending_upgrade(env: &Env) -> Option<(BytesN<32>, u32, u32, u32)> {
    storage::get_pending_upgrade(env).map(|proposal| {
        (
            proposal.new_wasm_hash,
            proposal.proposed_at_ledger,
            eta(proposal.proposed_at_ledger),
            expires_at(proposal.proposed_at_ledger),
        )
    })
}

/// Proposes a WASM upgrade. Stores the hash and the current ledger sequence.
/// Rejects if a proposal is already pending.
///
/// Must be called after `verify_multisig()` has been satisfied by the caller.
pub fn propose_upgrade(env: &Env, new_wasm_hash: BytesN<32>) -> Result<(), FactoryError> {
    if storage::get_pending_upgrade(env).is_some() {
        return Err(FactoryError::UpgradeAlreadyPending);
    }

    let proposal = PendingUpgrade {
        new_wasm_hash: new_wasm_hash.clone(),
        proposed_at_ledger: env.ledger().sequence(),
    };
    storage::set_pending_upgrade(env, &proposal);

    crate::events::FactoryEvents::upgrade_proposed(
        env,
        &new_wasm_hash,
        proposal.proposed_at_ledger,
        eta(proposal.proposed_at_ledger),
    );
    Ok(())
}

/// Executes a previously proposed upgrade during its 72-hour delay plus
/// seven-day execution window.
pub fn execute_upgrade(env: &Env) -> Result<(), FactoryError> {
    let proposal = storage::get_pending_upgrade(env).ok_or(FactoryError::NoPendingUpgrade)?;

    let ledger = env.ledger().sequence();
    if ledger < eta(proposal.proposed_at_ledger) {
        return Err(FactoryError::UpgradeTimelockNotExpired);
    }
    if ledger > expires_at(proposal.proposed_at_ledger) {
        return Err(FactoryError::UpgradeExpired);
    }

    // Apply the upgrade.
    env.deployer().update_current_contract_wasm(proposal.new_wasm_hash.clone());

    // Clear the pending proposal.
    storage::remove_pending_upgrade(env);

    // Bump the protocol version in factory storage.
    if let Some(mut fs) = storage::get_factory_storage(env) {
        fs.protocol_version += 1;
        storage::set_factory_storage(env, &fs);
        crate::events::FactoryEvents::upgrade_executed(
            env,
            &proposal.new_wasm_hash,
            fs.protocol_version,
        );
    }

    Ok(())
}

/// Clears an expired proposal. Anyone may call this permissionless cleanup.
pub fn expire_upgrade(env: &Env) -> Result<(), FactoryError> {
    let proposal = storage::get_pending_upgrade(env).ok_or(FactoryError::NoPendingUpgrade)?;
    let expires_at = expires_at(proposal.proposed_at_ledger);
    if env.ledger().sequence() <= expires_at {
        return Err(FactoryError::UpgradeNotExpired);
    }

    storage::remove_pending_upgrade(env);
    crate::events::FactoryEvents::upgrade_expired(
        env,
        &proposal.new_wasm_hash,
        expires_at,
    );
    Ok(())
}

/// Cancels a pending upgrade proposal. Must be called after multisig check.
pub fn cancel_upgrade(env: &Env) -> Result<(), FactoryError> {
    let proposal = storage::get_pending_upgrade(env).ok_or(FactoryError::NoPendingUpgrade)?;
    storage::remove_pending_upgrade(env);
    crate::events::FactoryEvents::upgrade_cancelled(env, &proposal.new_wasm_hash);
    Ok(())
}
