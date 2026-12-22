# Contract Upgrade Guide

This document explains how to safely upgrade CoralSwap Soroban contracts through the timelocked governance process.

## How Soroban Upgrades Work

Soroban contracts can be upgraded by replacing their WASM bytecode on-chain. The key mechanism is:

```rust
env.deployer().update_current_contract_wasm(new_wasm_hash);
```

This replaces the contract's executable code while preserving its **contract ID**, **address**, and **persistent storage**. The new WASM takes effect immediately after the call completes.

> **Warning**: The upgrade replaces code but not storage. If the new contract version changes data structures stored in contract storage, you must handle migration carefully. See [Storage Migrations](#storage-migrations) below.

## CoralSwap Upgrade Mechanism

CoralSwap implements a **timelocked multisig upgrade** process on the Factory contract. Upgrades cannot be applied instantly — a mandatory 72-hour waiting period protects users from malicious or rushed changes.

### Architecture

```
propose_upgrade() ──→ 72-hour timelock ──→ execute_upgrade()
       │                                          │
  multisig gate                              anyone can call
  (> n/2 signers)                       (after timelock expires)
       │
 cancel_upgrade() ←── multisig gate
```

### Timelock Parameters

| Parameter | Value |
|---|---|
| Delay | 72 hours |
| Delay in ledgers | ~51,840 (assuming 5-second ledger close) |
| Multisig threshold | strict majority: `n / 2 + 1` (i.e. `> n / 2`) where `n` = number of registered signers, counting distinct registered signers only |
| Max signers | 10 |

## Step-by-Step Upgrade Process

### 1. Build and Audit the New Contract

```bash
# Build the new contract version
make build

# Run the full test suite
make test

# Run clippy for lint checks
make lint
```

Ensure the new WASM has been audited or peer-reviewed before proposing an upgrade.

### 2. Install the New WASM On-Chain

```bash
NEW_WASM_HASH=$(stellar contract install \
  --wasm target/wasm32v1-none/release/coralswap_factory.wasm \
  --source deployer \
  --network mainnet)

echo "New WASM hash: $NEW_WASM_HASH"
```

Record this hash. It will be referenced in the proposal and can be verified independently by anyone.

### 3. Propose the Upgrade

The proposal requires authorization from a strict majority (`n/2 + 1`) of the registered multisig signers.

```bash
stellar contract invoke \
  --id $FACTORY_ID \
  --source signer1 \
  --network mainnet \
  -- \
  propose_upgrade \
  --signers '["<SIGNER_1>", "<SIGNER_2>"]' \
  --new_wasm_hash $NEW_WASM_HASH
```

This stores a `PendingUpgrade` record containing:
- The new WASM hash
- The ledger sequence at proposal time

An `UpgradeProposed` event is emitted on-chain.

**Constraint**: Only one proposal can be active at a time. If a proposal already exists, it must be cancelled or executed before a new one can be submitted.

### 4. Wait for the Timelock

The upgrade cannot be executed until 51,840 ledgers (~72 hours) have passed since the proposal.

Monitor the current ledger sequence:

```bash
stellar contract invoke \
  --id $FACTORY_ID \
  --network mainnet \
  -- \
  is_paused
```

Use a block explorer to track ledger progression and estimate when the timelock expires.

### 5. Execute the Upgrade

After the timelock has elapsed, anyone can trigger execution:

```bash
stellar contract invoke \
  --id $FACTORY_ID \
  --source deployer \
  --network mainnet \
  -- \
  execute_upgrade
```

This will:
1. Verify the timelock has expired (reverts with `UpgradeTimelockNotExpired` if too early)
2. Call `env.deployer().update_current_contract_wasm(new_wasm_hash)`
3. Clear the pending proposal
4. Increment `protocol_version` in Factory storage
5. Emit an `UpgradeExecuted` event

### 6. Verify the Upgrade

```bash
# Check the on-chain WASM hash matches
stellar contract info \
  --id $FACTORY_ID \
  --network mainnet
```

Compare the reported hash against `$NEW_WASM_HASH`.

## Cancelling an Upgrade

If a vulnerability is found in the proposed WASM or the upgrade is no longer needed, cancel it before execution:

```bash
stellar contract invoke \
  --id $FACTORY_ID \
  --source signer1 \
  --network mainnet \
  -- \
  cancel_upgrade \
  --signers '["<SIGNER_1>", "<SIGNER_2>"]'
```

Cancellation requires the same multisig threshold as proposing. This clears the `PendingUpgrade` record.

## Storage Migrations

Soroban upgrades replace WASM code but **do not modify existing storage**. This is the most dangerous aspect of contract upgrades.

### Storage Collision Risks

When storage types change between versions, the old data remains in storage under the same keys. The new code will attempt to deserialize this old data using the new type definitions, which can cause:

1. **Deserialization panics**: If a field is added without a default, reading old storage will fail.
2. **Silent data corruption**: If fields are reordered or types change, the deserializer may succeed but produce incorrect values.
3. **Inaccessible funds**: If the Pair storage structure changes and deserialization fails, reserves become locked.

### Safe Migration Strategies

#### Adding Fields

If you add a new field to a storage struct (e.g., adding a field to `FactoryStorage`):

- Use a new storage key for the new data rather than expanding the existing struct.
- Alternatively, include a migration function in the new WASM that reads the old struct format and writes the new format.

```rust
// New version — migration function called once after upgrade
pub fn migrate(env: Env) -> Result<(), FactoryError> {
    // Read old-format storage
    let old: OldFactoryStorage = env.storage().instance().get(&DataKey::Factory).unwrap();
    
    // Write new-format storage with default for new field
    let new = NewFactoryStorage {
        signers: old.signers,
        pair_wasm_hash: old.pair_wasm_hash,
        // ... copy all old fields ...
        new_field: default_value,
    };
    env.storage().instance().set(&DataKey::Factory, &new);
    Ok(())
}
```

#### Removing Fields

Removing a field from a `#[contracttype]` struct changes its serialization layout. The old data will fail to deserialize.

- Never remove fields from storage structs in a direct upgrade.
- Instead, mark them as deprecated and ignore them until a full migration is performed.

#### Renaming or Retyping Fields

This is equivalent to removing the old field and adding a new one — the same risks apply. Always use a migration function.

### Migration Checklist

- [ ] Compare `#[contracttype]` struct definitions between old and new versions field by field
- [ ] If any struct changed, write and test a `migrate()` function
- [ ] Test the migration against storage state exported from a testnet deployment
- [ ] Call `migrate()` immediately after `execute_upgrade` completes
- [ ] Verify all contract functions work correctly after migration on testnet before proposing a mainnet upgrade

## Upgrading Pair and LP Token Contracts

The Factory's `propose_wasm_hashes(signers, pair_hash, lp_hash)` entry point rotates the
WASM used by future pairs and LP tokens without upgrading Factory code. The same strict
majority and 72-hour timelock as Factory upgrades apply; anyone can execute after the
delay, while cancellation requires the multisig quorum.

### Patch procedure

1. Patch, test, and review both contracts as applicable. Build the production WASM and
   install each new WASM on-chain with `stellar contract install`; record and independently
   verify both hashes.
2. Pause pair creation while coordinating a critical incident, then submit the proposal:

   ```bash
   stellar contract invoke --id $FACTORY_ID --source signer1 --network mainnet -- \
     propose_wasm_hashes \
     --signers '["<SIGNER_1>", "<SIGNER_2>"]' \
     --pair_hash $NEW_PAIR_HASH \
     --lp_hash $NEW_LP_HASH
   ```

   Use the current hash for the contract that is not being patched.
3. Verify the `wasm_hashes_proposed` event contains both old and new pair/LP hashes.
   Wait the full 51,840-ledger delay. During the delay, quorum signers can call
   `cancel_wasm_hashes` if the patch is unsafe or no longer needed; this emits
   `wasm_hashes_cancelled` with the same old/new hash payload.
4. After the delay, call `execute_wasm_hashes`. Verify the
   `wasm_hashes_executed` event and `get_pair_wasm_hash` /
   `get_lp_token_wasm_hash` views before reopening pair creation.
5. Create and exercise a test pool with the new implementation before unpausing.
   `pair_implementation_version(pair)` reports the factory-side implementation
   generation assigned at creation. Its generation increments after each successful
   hash rotation; previously created pairs keep their original generation and code.
6. Unpause only after the new pool and patched LP token have been verified.

### Existing pairs and LP tokens: liquidity migration

Existing pairs and their LP tokens are **not upgraded in place**. V1 does not provide
an upgrade entry point on either contract, and this policy deliberately avoids adding
a privileged code-replacement path to user-held pools. The factory version view makes
old and new pools distinguishable, but does not change the behavior or balances of an
old pool.

For a bug affecting existing pools, pause new pair creation and affected pair operations
as appropriate, publish the affected pair list and migration instructions, and have
liquidity providers withdraw through the existing pair before depositing into a newly
created, patched pool. If a vulnerable path makes normal withdrawal unsafe, keep the
affected pool frozen and coordinate a separately audited recovery/migration procedure;
do not represent hash rotation as a repair for already deployed contracts.

The unused concentrated-pair WASM hash has been removed from factory storage and views.
The legacy `initialize` argument remains accepted for client compatibility and is ignored;
the Factory does not currently deploy concentrated pairs.

## Emergency Procedures

If a critical vulnerability is discovered in a deployed contract:

1. **Pause the protocol** immediately using `Factory::pause()` with multisig authorization.
2. **Propose the fix** via `propose_wasm_hashes()` with the patched pair and/or LP-token
   WASM hashes. Use `propose_upgrade()` only when the Factory code itself must change.
3. The 72-hour timelock still applies — there is no emergency bypass. This is a deliberate security trade-off that prevents malicious instant upgrades at the cost of slower emergency response.
4. If the vulnerability allows fund extraction, communicate with users to withdraw liquidity while the protocol is paused.
5. Execute the upgrade after the timelock expires, then unpause.
