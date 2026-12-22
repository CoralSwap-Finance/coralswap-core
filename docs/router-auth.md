# Router Auth Trees

Scoped auth expectations for router entry points (issue #487).

## swap_exact_tokens_for_tokens / swap_exact_tokens_multi_hop
- Root: `to.require_auth()` on router method (`swap_exact_tokens_for_tokens` or `swap_exact_tokens_multi_hop` args include `to`).
- Sub-invocations:
  - `token_in.transfer(from=to, to=first_pair, amount=amount_in)`
  - For each hop: pair swap is invoked by router (no user auth), and intermediate outputs are paid directly pair->next_pair/recipient.

## swap_tokens_for_exact_tokens
- Root: `to.require_auth()` on router method.
- Sub-invocations:
  - `token_in.transfer(from=to, to=first_pair, amount=amount_in_needed)`

## add_liquidity
- Root: `to.require_auth()` on router method.
- Sub-invocations:
  - `token_0.transfer(from=to, to=pair, amount_0)`
  - `token_1.transfer(from=to, to=pair, amount_1)`

## remove_liquidity
- Root: `to.require_auth()` on router method.
- Sub-invocations:
  - `pair.deposit_lp(from=to, amount=liquidity)` (pair enforces `from.require_auth()`)

## commit_swap
- Root: `sender.require_auth()` on router method.
- No token/pair sub-invocations.

## reveal_swap
- No direct `require_auth`; authorization is enforced by the inner swap's `to.require_auth()` where `to == sender`.
- Sub-invocations: same as exact-in swap path execution.

## sweep
- Root: governance (`factory.fee_to_setter`) `require_auth()`.
- Sub-invocation: `token.transfer(from=router, to=recipient, amount=balance)`.

## set_hubs / set_commit_config
- `set_hubs`: currently no auth (see issue #290, out of scope here).
- `set_commit_config`: governance (`factory.fee_to_setter`) `require_auth()`.

## Notes
- Tests in `contracts/router/src/test/auth_matrix.rs` use `mock_auths` (no blanket `mock_all_auths`) to pin required trees.
