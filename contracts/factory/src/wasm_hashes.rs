use crate::errors::FactoryError;
use crate::storage::{self, PendingWasmHashes};
use soroban_sdk::{BytesN, Env};

pub fn propose(
    env: &Env,
    new_pair_hash: BytesN<32>,
    new_lp_hash: BytesN<32>,
) -> Result<(), FactoryError> {
    if storage::get_pending_wasm_hashes(env).is_some() {
        return Err(FactoryError::WasmHashesAlreadyPending);
    }
    if storage::get_pending_upgrade(env).is_some() {
        return Err(FactoryError::UpgradeAlreadyPending);
    }

    let mut factory_storage =
        storage::get_factory_storage(env).ok_or(FactoryError::NotInitialized)?;
    let proposal = PendingWasmHashes {
        old_pair_hash: factory_storage.pair_wasm_hash.clone(),
        old_lp_hash: factory_storage.lp_token_wasm_hash.clone(),
        new_pair_hash: new_pair_hash.clone(),
        new_lp_hash: new_lp_hash.clone(),
        proposed_at_ledger: env.ledger().sequence(),
    };
    storage::set_pending_wasm_hashes(env, &proposal);
    crate::events::FactoryEvents::wasm_hashes_proposed(
        env,
        &proposal.old_pair_hash,
        &proposal.old_lp_hash,
        &new_pair_hash,
        &new_lp_hash,
    );
    Ok(())
}

pub fn execute(env: &Env) -> Result<(), FactoryError> {
    let proposal =
        storage::get_pending_wasm_hashes(env).ok_or(FactoryError::NoPendingWasmHashes)?;
    let elapsed = env.ledger().sequence().saturating_sub(proposal.proposed_at_ledger);
    if elapsed < crate::upgrade::UPGRADE_DELAY_LEDGERS {
        return Err(FactoryError::WasmHashesTimelockNotExpired);
    }

    let mut factory_storage =
        storage::get_factory_storage(env).ok_or(FactoryError::NotInitialized)?;
    let next_version = storage::get_current_pair_implementation_version(env)
        .checked_add(1)
        .ok_or(FactoryError::PairImplementationVersionExhausted)?;
    factory_storage.pair_wasm_hash = proposal.new_pair_hash.clone();
    factory_storage.lp_token_wasm_hash = proposal.new_lp_hash.clone();
    storage::set_factory_storage(env, &factory_storage);

    storage::set_current_pair_implementation_version(env, next_version);
    storage::remove_pending_wasm_hashes(env);
    crate::events::FactoryEvents::wasm_hashes_executed(
        env,
        &proposal.old_pair_hash,
        &proposal.old_lp_hash,
        &proposal.new_pair_hash,
        &proposal.new_lp_hash,
    );
    Ok(())
}

pub fn cancel(env: &Env) -> Result<(), FactoryError> {
    let proposal =
        storage::get_pending_wasm_hashes(env).ok_or(FactoryError::NoPendingWasmHashes)?;
    crate::events::FactoryEvents::wasm_hashes_cancelled(
        env,
        &proposal.old_pair_hash,
        &proposal.old_lp_hash,
        &proposal.new_pair_hash,
        &proposal.new_lp_hash,
    );
    storage::remove_pending_wasm_hashes(env);
    Ok(())
}
