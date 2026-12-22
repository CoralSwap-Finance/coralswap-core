# CoralSwap Indexer Guide

This document describes the event shapes, emission semantics, and indexing recommendations for off-chain indexers, analytics services, and client applications interacting with CoralSwap.


## 1. Overview

CoralSwap contracts emit structured events on the Stellar Soroban network using the contract event system. Events are organized by contract:

- **Factory Contract**: Emits protocol lifecycle events, pause/resume state transitions, per-pair freeze status, pair registrations, and contract upgrades.
- **Pair Contracts**: Emits liquidity pool operations (swap, mint, burn, sync, flash loan) and protocol fee collections.

---

## 2. Factory Events

Every Factory event below is a Soroban `#[contractevent]`. Topic 0 is the event
symbol; subsequent topics are listed in order. All non-topic fields are
serialized as a named data map (not a tuple). Unless noted, events are emitted
by the Factory contract.

| Event | Additional topics | Data map fields |
|---|---|---|
| `initialized` | — | `signers: Vec<Address>`, `pair_wasm_hash: BytesN<32>`, `concentrated_pair_wasm_hash: BytesN<32>`, `lp_token_wasm_hash: BytesN<32>`, `fee_to_setter: Address` |
| `pair_created` | `token_a: Address`, `token_b: Address` | `pair: Address`, `pair_index: u32` |
| `paused` | — | `authority_kind: AuthorityKind`, `signers: Vec<Address>` |
| `unpaused` | — | `authority_kind: AuthorityKind`, `signers: Vec<Address>` |
| `sync` | — | `paused: bool`, `pair_count: u32` |
| `pair_frozen_event` | `pair: Address` | `authority_kind: AuthorityKind`, `signers: Vec<Address>`, `ledger: u32` |
| `pair_unfrozen_event` | `pair: Address` | `authority_kind: AuthorityKind`, `signers: Vec<Address>`, `ledger: u32` |
| `fee_to_set` | — | `fee_to: Option<Address>` |
| `protocol_fee_updated` | — | `old_fee_to: Option<Address>`, `new_fee_to: Option<Address>`, `old_fee_bps: u32`, `new_fee_bps: u32` |
| `fee_to_setter_changed` | — | `old_setter: Address`, `new_setter: Address` |
| `pair_fee_override_set` | `pair: Address` | `old_fee_bps: u32`, `new_fee_bps: u32`, `ledger: u32` |
| `pair_lp_token_pause_changed` | `pair: Address` | `setter: Address`, `paused: bool` |
| `pair_stale_threshold_changed` | `pair: Address` | `setter: Address`, `threshold: u32` |
| `protocol_fee_collected` | `token: Address` | `amount: i128` |
| `upgrade_proposed` | `new_wasm_hash: BytesN<32>` | — |
| `upgrade_executed` | — | `new_version: u32` |
| `upgrade_cancelled` | `wasm_hash: BytesN<32>` | — |
| `proposal_created` | — | `id: u32`, `target: Address`, `function: Symbol`, `args: Vec<Val>`, `proposed_at_ledger: u32` |
| `proposal_queued` | — | `id: u32`, `target: Address`, `queued_at_ledger: u32` |
| `proposal_executed` | — | `id: u32`, `target: Address`, `ledger: u32` |

`AuthorityKind` is the contract enum with variants `Setter` and `Multisig`.
Pause and unpause currently require the multisig and include the full submitted
signer list. `freeze_pair` can use either the fee-to-setter fast path or a
multisig quorum; its event identifies which authority acted and carries the
signer list (the setter path contains the singleton setter). `unfreeze_pair`
requires multisig. Freeze/unfreeze additionally include the ledger sequence.

`resume()` is an alias for `unpause()` and emits only `unpaused`. Indexers
should consume `paused` and `unpaused`; there is no `resumed` event. `sync()`
is a heartbeat carrying the current pause state and total pair count.

For `pair_created`, `token_a` and `token_b` are the canonical sorted token
addresses. `pair_index` is zero-based and identifies the new pair's position
in the factory's creation sequence.

The fee configuration entry points emit both `fee_to_set` and
`protocol_fee_updated` on each successful change. `protocol_fee_collected` is
the Factory's accounting notification after a registered pair records its
transferred fee; it is separate from the Pair's `protocol_fee` distribution
event.

---

## 3. Pair Events

| Event | Topic 0 | Topic 1 | Data Tuple | Description |
|---|---|---|---|---|
| `swap` | `Symbol("swap")` | `sender: Address` (+ Topic 2 `token_a: Address`, Topic 3 `token_b: Address`, see 3.1) | `(amount_a_in: i128, amount_b_in: i128, amount_a_out: i128, amount_b_out: i128, fee_bps: u32, to: Address)` | Token swap executed. |
| `mint` | `Symbol("mint")` | `sender: Address` | `(amount_a: i128, amount_b: i128)` | Liquidity deposited; LP tokens minted. |
| `burn` | `Symbol("burn")` | `sender: Address` | `(amount_a: i128, amount_b: i128, to: Address)` | Liquidity removed; LP tokens burned. |
| `sync` | `Symbol("sync")` | — | `(reserve_a: i128, reserve_b: i128)` | Pair reserves updated or synced. |
| `flash_loan` | `Symbol("flash_loan")` | `receiver: Address` | `(amount_a: i128, amount_b: i128, fee_a: i128, fee_b: i128, fee_bps: u32)` | Flash loan completed. Zero-amount calls no-op without emitting. |
| `burn_ss` | `Symbol("burn_ss")` | `to: Address` | `(lp_amount: i128, preferred_token: Address, total_out: i128)` | Single-sided liquidity burn. |
| `mint_1t` | `Symbol("mint_1t")` | `sender: Address` | `(token_in: Address, amount_in: i128, swap_amount: i128, lp_minted: i128)` | Single-sided liquidity mint. |
| `protocol_fee` | `Symbol("protocol_fee")` | `fee_to: Address` | `(amount_a: i128, amount_b: i128)` | Accumulated protocol fees distributed. |

### 3.1 Swap Topic Shape

The `swap` event carries four topics:

| Index | Value | Notes |
|---|---|---|
| 0 | `Symbol("swap")` | Event name. |
| 1 | `sender: Address` | Unchanged from the original shape. |
| 2 | `token_a: Address` | Pair's canonical first token (lower address). |
| 3 | `token_b: Address` | Pair's canonical second token (higher address). |

- `amount_a_*` in the data tuple always refers to `token_a` (topic 2) and `amount_b_*` to `token_b` (topic 3), so a swap can be decoded without reading the pair's `token_a()`/`token_b()` views.
- Topics 0 and 1 keep their original positions; the token topics are appended, so filters that match on `(Symbol("swap"), sender)` prefixes keep working. Indexers that asserted an exact topic count of 2 must accept 4.
- To index all swaps touching a token, filter on topic 2 **or** topic 3 equal to that token address.

---

## 4. Indexer Integration Recommendations

1. **Heartbeat & Resumption Detection**:
   - Subscribe to Factory topics `Symbol("paused")` and `Symbol("unpaused")`.
   - Call `factory.sync()` periodically or on restart to refresh state cache without full contract introspection.
2. **Deterministic LP Token Metadata**:
   - LP tokens generated by the Factory follow deterministic metadata: `name = CORAL-SWAP-LP-<HEX8>` and `symbol = CLP-<HEX8>` (derived from SHA-256 of canonical pair addresses).
3. **Flash Loan Ingestion**:
   - `flash_loan(0, 0)` is a clean no-op and does not emit a `flash_loan` event. Only non-zero executed loans emit events.
