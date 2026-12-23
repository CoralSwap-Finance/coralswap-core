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

CoralSwap implements a **timelocked multisig upgrade** process on the Factory contract. Upgrades cannot be applied instantly — a mandatory 72-hour waiting period protects users from malicious or rushed changes. Each proposal then has a seven-day execution window; after it closes, the proposal cannot be executed and must be cleared permissionlessly.

### Architecture

```
propose_upgrade() ──→ 72-hour delay ──→ 7-day execution window
       │                                       │
  multisig gate                   anyone can execute or expire
  (> n/2 signers)                              │
       └── cancel_upgrade() ←── multisig      └── expire_upgrade()
```

### Timelock Parameters

| Parameter | Value |
|---|---|
| Delay | 72 hours |
| Delay in ledgers | ~51,840 (assuming 5-second ledger close) |
| Execution grace period | 7 days after the delay |
| Grace period in ledgers | ~120,960 |
| Expiry | `proposed_at + 51,840 + 120,960`; execution is valid through this ledger |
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
- The earliest execution ledger (`eta = proposed_at + 51,840`)
- The last execution ledger (`expires_at = eta + 120,960`)

A `prop_upg` event is emitted on-chain with the WASM hash, proposal ledger,
and `eta`. Use `get_pending_upgrade` to retrieve
`(new_wasm_hash, proposed_at_ledger, eta, expires_at)`.

**Constraint**: Only one proposal can be active at a time. If a proposal
already exists, it must be cancelled, executed, or cleared after expiry before
a new one can be submitted.

### 4. Wait for the Timelock

The upgrade cannot be executed until `eta`, 51,840 ledgers (~72 hours) after
the proposal.

Monitor the proposal's `eta` and `expires_at` using `get_pending_upgrade`:

```bash
stellar contract invoke \
  --id $FACTORY_ID \
  --network mainnet \
  -- \
  get_pending_upgrade
```

Plan execution between `eta` and `expires_at` inclusive. If the window is
missed, the proposal becomes unusable.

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
1. Reject execution before `eta` with `UpgradeTimelockNotExpired`, or after `expires_at` with `UpgradeExpired`
2. Call `env.deployer().update_current_contract_wasm(new_wasm_hash)`
3. Clear the pending proposal
4. Increment `protocol_version` in Factory storage
5. Emit an `upgraded` event containing the applied WASM hash and new protocol version

An expired `execute_upgrade` call returns `UpgradeExpired`. Soroban rolls back
storage changes when a contract call returns an error, so clearing is a
separate permissionless call: invoke `expire_upgrade` after `expires_at`. It
removes the pending proposal and emits `upg_exp` with its hash and expiry
ledger. This cleanup does not require a multisig cancellation.

### 6. Verify the Upgrade

```bash
# Check the on-chain WASM hash matches
stellar contract info \
  --id $FACTORY_ID \
  --network mainnet
```

Compare the reported hash against `$NEW_WASM_HASH`.

## Cancelling an Upgrade

If a vulnerability is found in the proposed WASM or the upgrade is no longer
needed, cancel it before expiry:

```bash
stellar contract invoke \
  --id $FACTORY_ID \
  --source signer1 \
  --network mainnet \
  -- \
  cancel_upgrade \
  --signers '["<SIGNER_1>", "<SIGNER_2>"]'
```

Cancellation requires the same multisig threshold as proposing. This clears
the `PendingUpgrade` record and emits `upg_canc` with the cancelled WASM hash.

## Upgrade Events

| Event topic | Data | Meaning |
|---|---|---|
| `prop_upg` | `(new_wasm_hash: BytesN<32>, proposed_at: u32, eta: u32)` | Multisig proposed an upgrade and its earliest execution ledger. |
| `upg_canc` | `new_wasm_hash: BytesN<32>` | Multisig cancelled the proposal. |
| `upg_exp` | `(new_wasm_hash: BytesN<32>, expires_at: u32)` | Anyone cleared the proposal after its execution window expired. |
| `upgraded` | `(new_wasm_hash: BytesN<32>, new_version: u32)` | The factory applied this WASM hash. |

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

The Factory's upgrade mechanism only covers the **Factory contract itself**. Pair and LP Token contracts are deployed from WASM hashes stored in the Factory.

To deploy new versions of Pair or LP Token contracts:

1. Install the new WASM on-chain and record the hash.
2. Update the stored `pair_wasm_hash` or `lp_token_wasm_hash` in the Factory (this requires a Factory code change to expose a setter, or a Factory upgrade that updates these values).
3. **Existing pairs are not affected** — they continue running the WASM they were deployed with.
4. Only **newly created pairs** will use the updated WASM hash.

> Upgrading existing Pair contracts individually would require each Pair to have its own upgrade mechanism, which is not implemented in V1. Plan for this if per-pair upgrades are needed.

## Emergency Procedures

If a critical vulnerability is discovered in a deployed contract:

1. **Pause the protocol** immediately using `Factory::pause()` with multisig authorization.
2. **Propose the fix** via `propose_upgrade()` with the patched WASM hash.
3. The 72-hour timelock still applies — there is no emergency bypass. This is a deliberate security trade-off that prevents malicious instant upgrades at the cost of slower emergency response.
4. If the vulnerability allows fund extraction, communicate with users to withdraw liquidity while the protocol is paused.
5. Execute the upgrade during its seven-day window after the timelock opens,
   then unpause.
