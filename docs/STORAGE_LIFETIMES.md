# Storage-Lifetime Contract (issue #385)

Soroban ledger storage is rent-based: every entry carries an expiry ledger,
and once it expires the data is gone. The TTL fixes (storage-expiry
hardening, PR #406 and the shared TTL policy in `contracts/shared`) added
`extend_ttl` calls across the codebase. This document is the **written
guarantee** of entry lifetimes so that other teams writing to the same
storage (rewards modules, future staking) cannot silently skip extension
and let live state expire.

The single source of truth for the numeric policy is
`contracts/shared/src/lib.rs`. The numbers below assume ~5s ledger close
times (cadence math is documented in the shared crate).

## Policy summary

| Policy constant(s)                  | Applies to                  | Threshold | Extend to |
|-------------------------------------|-----------------------------|-----------|-----------|
| `INSTANCE_TTL_THRESHOLD` / `INSTANCE_TTL_EXTEND_TO` | pair + router instance storage | 3.5 days (60_480 ledgers) | 7 days (120_960 ledgers) |
| `FACTORY_INSTANCE_THRESHOLD` / `FACTORY_INSTANCE_BUMP_AMOUNT` | factory instance storage | 1 day (17_280) | 30 days (518_400) |
| `FACTORY_PERSISTENT_THRESHOLD` / `FACTORY_PERSISTENT_EXTEND_TO` | factory per-pair registry, flags, overrides, and pair indexes | 1 day (17_280) | 30 days (518_400) |
| `REENTRANCY_TTL_THRESHOLD` / `REENTRANCY_TTL_EXTEND_TO` | pair reentrancy-lock flips | 5_000 ledgers | 7 days (120_960) |
| `LP_PERSISTENT_THRESHOLD` / `LP_PERSISTENT_EXTEND_TO` | LP-token persistent entries (balances, allowances, nonces) | 30 days (518_400) | 60 days (1_036_800) |

## Storage map by contract

### Factory (global instance config + persistent pair data)

| Entry | Type | Written by | Refresh point |
|---|---|---|---|
| `Factory` (signers, wasm hashes, version, pause, fee config) | instance | `initialize`, `pause`, `unpause`, `set_fee_to`, `set_fee_to_setter`, `propose_upgrade`, `execute_upgrade`, `cancel_upgrade` | every write (`storage::extend_instance_ttl`) |
| `Pair(t0, t1)`, `IsPair(pair)`, `IsLpToken(token)` | persistent | `create_pair` | writes and successful reads (`FACTORY_PERSISTENT_*`) |
| `PairAt(index)` | persistent | `create_pair` | writes and successful paginated reads (`FACTORY_PERSISTENT_*`) |
| `TotalPairs` | instance | `create_pair` | every write (`storage::extend_instance_ttl`) |
| `PendingUpgrade` | instance | `propose_upgrade`, `cancel_upgrade` | `propose_upgrade` |
| `PairFeeOverride(pair)` | persistent | `set_pair_fee` | writes and successful reads (`FACTORY_PERSISTENT_*`); removed when cleared |
| `PairFrozen(pair)` | persistent | `freeze_pair`, `unfreeze_pair` | writes and successful reads (`FACTORY_PERSISTENT_*`); removed when unfrozen |
| `protocol_fee_balance` accumulator | instance | `deposit_protocol_fee` | `deposit_protocol_fee` |

`PairList` has been replaced by indexed `PairAt(index)` entries; the factory
instance entry no longer grows with the number of pairs. `is_pair` performs
only a direct persistent lookup; it does not scan a global list. Each
persistent pair entry is extended to 30 days on write and on successful read.
Consequently, testnet operators must keep active pair records warm through
normal use or pagination. If a pair record expires after 30 days without being
read, its registry/index entry cannot be recovered automatically.

The instance TTL is extended on mutating factory entry points. Views do not
extend instance TTL. Persistent factory lookups are an intentional exception:
successful reads extend only the accessed pair entry, so the swap-path reads
remain independent of the total pair count.

#### Testnet factory storage cutover

This storage-layout change is not an in-place migration. Existing testnet
factories store their pair mappings and `PairList` in instance storage; the new
implementation reads persistent mappings and indexed `PairAt` entries. Do not
upgrade an existing testnet factory to this layout, because its old registry
will not be visible to the new code.

For a testnet cutover:

1. Announce a maintenance window and record the old factory, router, pair, and
   LP-token addresses plus each pool's token pair and reserves.
2. Stop new routing through the old deployment and pause it if governance
   quorum is available. Keep the old factory/router deployed so existing pairs
   retain their factory and users can remove liquidity.
3. Build and deploy a fresh factory with the new storage layout, then deploy a
   router configured to use it. Create replacement pairs and seed liquidity
   from assets withdrawn from the old pools.
4. Update testnet applications, scripts, and indexers to the new factory,
   router, pair, and LP-token addresses. Preserve the old address/event history
   as a retired deployment; old LP tokens and pairs are not migrated.
5. Verify the new factory's pair count and paginated registry, and exercise
   swaps on each replacement pool before reopening testnet traffic.

Never attempt this cutover on mainnet without a separately reviewed migration
design that preserves user assets and the existing factory identity.

### Pair (all instance storage)

| Entry | Type | Written by | Refresh point |
|---|---|---|---|
| `Pair` state (reserves, tokens, factory, lp_token, k_last) | instance | `initialize`, `mint`, `burn`, `burn_single_side`, `swap`, `sync`, `flash_loan` | every mutating entrypoint (`extend_instance_ttl`) |
| `ProtocolFeeA` / `ProtocolFeeB` accumulators | instance | `swap` (when protocol fee is active) | `swap` |
| fee-state / dynamic-fee accumulators | instance | `sync`, `swap` | `sync` |
| reentrancy lock flag | instance | `flash_loan` guard flip | `extend_reentrancy_ttl` at every flip (acquire and release). The flag shares the instance entry with `PairState`, so it cannot expire on its own; the 5_000-ledger floor must stay >= `REENTRANCY_MAX_HOLD_LEDGERS` (720), enforced by compile-time asserts in `contracts/shared` and by `pair::test::reentrancy` (issue #362). The lock must never lapse while held — fail-locked, not fail-open |
| `Frozen` flag | instance | `set_frozen` (factory contract only) | `set_frozen` (`extend_instance_ttl`); the incident-response halt, cleared by an unfreeze |
| oracle observations | instance | oracle update paths | same write |

### Router (all instance storage)

| Entry | Type | Written by | Refresh point |
|---|---|---|---|
| `CommitConfig`, `CommitCount`, `Factory` | instance | `set_commit_config`, `set_factory` (admin) | write paths |
| commits (hash, nonce, ledger) | instance | `commit`, `reveal` (prune/overwrite) | `commit` |

### LpToken (persistent entries + instance config)

| Entry | Type | Written by | Refresh point |
|---|---|---|---|
| balances (`Balance(owner)`) | **persistent** | `mint`, `burn`, `transfer` | every write (`LP_PERSISTENT_THRESHOLD`/`EXTEND_TO`) — balances MUST survive idle wallets |
| allowances (`Allowance(from, spender)`) | **persistent** | `approve` | `approve` (extended to the requested expiration ledger) |
| permit nonces | **persistent** | `permit` | `permit` |
| admin / metadata / pause config | instance | `initialize`, admin setters | write paths |

Persistent balances deliberately outlive instance storage: an LP holder who
never transacts again must still find their balance after 30 days. The
60-day extend-to window means an entry touched once every ~2 months is
effectively immortal.

## The contract (rules other teams must follow)

1. **Every `storage().set` pairs with an `extend_ttl` call** on the same
   entry (or a documented group extension covering it) in the same
   call path. Instance writes inside the four core contracts pair with
   `coralswap_shared::extend_instance_ttl` / `extend_factory_instance_ttl` /
   `extend_reentrancy_ttl`; LP persistent writes pair with the
   `LP_PERSISTENT_*` policy.
2. **Choose the storage type deliberately**: per-contract configuration and
   hot state → instance; user-owned assets/authorizations that must outlive
   idle periods → persistent.
3. **Views should not extend TTL unless the storage policy explicitly requires
   access-based persistence.** The factory's persistent pair records are such
   an exception; other views retain their documented non-extending behavior.
4. **New storage maps added by other teams** (rewards, staking) must publish
   their threshold/extend-to constants in `contracts/shared` (or document
   their own policy here) and follow rule 1.
5. **Storage-key symbols are stable forever** — see
   `docs/NAMING_CONVENTIONS.md`; renaming a key orphans on-chain state.

Enforcement: the PR-template checklist item "Any new `storage().set` writes
are paired with an `extend_ttl` call" must be satisfied (or explicitly
waived with a reason) in every review.
