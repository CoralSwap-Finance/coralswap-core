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
| `REENTRANCY_TTL_THRESHOLD` / `REENTRANCY_TTL_EXTEND_TO` | pair reentrancy-lock flips | 5_000 ledgers | 7 days (120_960) |
| `LP_INSTANCE_TTL_THRESHOLD` / `LP_INSTANCE_TTL_EXTEND_TO` | LP-token instance storage | 35 days (604_800) | 60 days (1_036_800) |
| `LP_PERSISTENT_THRESHOLD` / `LP_PERSISTENT_EXTEND_TO` | LP-token persistent entries (balances, allowances, nonces) | 35 days (604_800) | 60 days (1_036_800) |

## Storage map by contract

### Factory (all instance storage)

| Entry | Type | Written by | Refresh point |
|---|---|---|---|
| `Factory` (signers, wasm hashes, version, pause, fee config) | instance | `initialize`, `pause`, `unpause`, `set_fee_to`, `set_fee_to_setter`, `propose_upgrade`, `execute_upgrade`, `cancel_upgrade` | every write (`storage::extend_instance_ttl`) |
| `Pair(t0, t1)` registry | instance | `create_pair` | `create_pair` |
| `PairList`, `TotalPairs` | instance | `create_pair` | `create_pair` |
| `PendingUpgrade` | instance | `propose_upgrade`, `cancel_upgrade` | `propose_upgrade` |
| `PairFeeOverride(pair)` | instance | `set_pair_fee` | `set_pair_fee` |
| `PairFrozen(pair)` | instance | `freeze_pair`, `unfreeze_pair` | both (`storage::extend_instance_ttl`); entries are **removed** when unfrozen, so an unfreeze leaves no key behind |
| `protocol_fee_balance` accumulator | instance | `deposit_protocol_fee` | `deposit_protocol_fee` |

Lifetime guarantee: instance entries are extended to ≥ 30 days on every
mutating entry point, so idle-but-initialized factories never expire. Reads
(`get_pair`, views) do **not** extend TTL — they may be called at any time
and simply return `None` / defaults if storage is gone.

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
| balances (`Balance(owner)`) | **persistent** | `mint`, `burn`, `transfer` | every balance write (`LP_PERSISTENT_THRESHOLD`/`EXTEND_TO`) — balances MUST survive idle wallets |
| allowances (`Allowance(from, spender)`) | **persistent** | `approve`, `permit`, `transfer_from`, `burn_from` | approval writes use the requested expiration ledger; spending refreshes a remaining allowance to that ledger |
| permit nonces | **persistent** | `permit` | `permit` (`LP_PERSISTENT_THRESHOLD`/`EXTEND_TO`) |
| admin / metadata / total supply / pause config | instance | `initialize`, admin setters, `pause`, `unpause`, `mint`, `burn`, `burn_from` | every mutating entry point (`initialize`, admin setters, pause controls, `approve`, `permit`, transfers, mint, and burns) calls `extend_lp_instance_ttl` |

The LP instance and persistent thresholds are 35 days, intentionally above a
30-day monthly-use interval. Every successful mutating LP-token entry point
refreshes the instance to 60 days when its remaining TTL falls below 35 days.
Persistent balance writes use the same threshold/extend-to window; a monthly
transfer refreshes both sides. Allowance expirations and permit deadlines are
limited to `current_ledger + env.storage().max_ttl()`, so a live authorization
never claims a lifetime beyond the network's maximum entry TTL. With monthly
use, instance state, active balances, and refreshed allowances remain live
through a year of ledger advancement.

## The contract (rules other teams must follow)

1. **Every `storage().set` pairs with an `extend_ttl` call** on the same
   entry (or a documented group extension covering it) in the same
   call path. Instance writes inside the core contracts pair with
   `coralswap_shared::extend_instance_ttl` / `extend_factory_instance_ttl` /
   `extend_reentrancy_ttl` / `extend_lp_instance_ttl`; LP persistent writes
   pair with the `LP_PERSISTENT_*` policy.
2. **Choose the storage type deliberately**: per-contract configuration and
   hot state → instance; user-owned assets/authorizations that must outlive
   idle periods → persistent.
3. **Views never extend TTL.** If a view returns defaults because storage
   expired, that is the documented behaviour — do not "fix" it by extending
   in read paths.
4. **New storage maps added by other teams** (rewards, staking) must publish
   their threshold/extend-to constants in `contracts/shared` (or document
   their own policy here) and follow rule 1.
5. **Storage-key symbols are stable forever** — see
   `docs/NAMING_CONVENTIONS.md`; renaming a key orphans on-chain state.

Enforcement: the PR-template checklist item "Any new `storage().set` writes
are paired with an `extend_ttl` call" must be satisfied (or explicitly
waived with a reason) in every review.
