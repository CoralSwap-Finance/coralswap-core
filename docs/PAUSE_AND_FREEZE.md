# Protocol Pause vs. Per-Pair Freeze Interaction

Design note for issue #343 defining how global factory `paused` state composes with per-pair `frozen` state (`freeze_pair` / `unfreeze_pair`, #127).

## 1. Scope and Semantics

| Mechanism | Storage & Scope | Entrypoints | Error Returned |
|---|---|---|---|
| **Global `paused`** | `FactoryStorage.paused: bool` (protocol-wide, affects `create_pair` and all pairs) | `Factory::pause`, `Factory::unpause` / `Factory::resume` | `FactoryError::ProtocolPaused` / `PairError::ProtocolPaused` |
| **Per-pair `frozen`** | Per-pair flag (`Pair::set_frozen` + factory registry flag) | `Factory::freeze_pair`, `Factory::unfreeze_pair` | `PairError::ContractFrozen` |

- **`paused`** is a protocol-wide circuit breaker used during protocol-level emergencies or upgrades.
- **`frozen`** is a surgical containment flag for a single compromised or misbehaving pool without halting unrelated pairs.
- During a per-pair freeze, `swap`, `mint`, `mint_with_one_token`, `burn_single_side`, and `flash_loan` reject with `PairError::ContractFrozen`, while proportional `burn` stays open so LPs can withdraw their share.

## 2. Precedence and Composition Rules

`paused` and `frozen` are **independent, orthogonal booleans** - neither overwrites the other:

1. **Effective operational gate:** A guarded pair operation is allowed only when **both** `!factory_paused` and `!pair_frozen` hold (`effective_halt = paused || frozen`).
2. **Global `paused` takes check precedence:** Guarded pair entrypoints check global `paused` before per-pair `frozen` (returning `ProtocolPaused` when both are true).
3. **No cross-clearing on recovery:**
   - Calling `Factory::unpause` clears global `paused` **only**; any pair that was individually frozen via `freeze_pair` remains `frozen` until `Factory::unfreeze_pair` is called.
   - Calling `Factory::unfreeze_pair` clears that pair's `frozen` flag **only**; if the protocol is still globally `paused`, the pair remains halted by `paused` until `Factory::unpause` succeeds.
4. **Freezing while paused is valid:** `Factory::freeze_pair` may be called even when the factory is already `paused` so operators can isolate a suspect pair before unpausing the rest of the protocol.

## 3. Authorization Matrix

| Action | Required Authority | Rationale |
|---|---|---|
| `Factory::pause` | Multisig quorum (`> n/2` signers) | Halts the entire protocol. |
| `Factory::unpause` / `resume` | Multisig quorum (`> n/2` signers) | Re-enables protocol-wide activity. |
| `Factory::freeze_pair` | `fee_to_setter` (single key) **or** multisig quorum | Fast containment during an active exploit; cannot move funds. |
| `Factory::unfreeze_pair` | Multisig quorum (`> n/2` signers) only | Reopening a frozen pool is the risky direction, so the single `fee_to_setter` key cannot unfreeze. |

## 4. Events and Auditability

- `Factory::pause` / `unpause` emit `("paused",)` and `("unpaused",)` / `("resumed",)`.
- `Factory::freeze_pair` / `unfreeze_pair` emit `PairFrozenEvent { pair, by, ledger }` and `PairUnfrozenEvent { pair, by, ledger }`, and update both the pair contract and factory registry atomically in one transaction (`PairFreezeFailed` on failure).
