# Deterministic Pair-Address Salt and Collision Model

Documents how `Factory::create_pair` and `Factory::derive_pair_address` compute deterministic pair addresses and handle duplicate salts (issue #334).

## Salt Derivation

1. Inputs `(token_a, token_b)` are rejected if `token_a == token_b` (`FactoryError::IdenticalTokens`).
2. Tokens are canonically ordered so `token_0 < token_1`.
3. The deployment salt is `sha256(token_0.to_xdr() || token_1.to_xdr())`.
4. The pair contract is deployed at `deployer().with_current_contract(salt)`.

## Collision Model

- **Distinct pairs:** Soroban `Address::to_xdr()` encodes a canonical `SCAddress` (fixed discriminant + 32-byte key/contract hash), so `xdr(token_0) || xdr(token_1)` is unambiguous for distinct ordered pairs `(token_0, token_1)`. Finding two distinct ordered pairs that hash to the same 256-bit SHA-256 digest is computationally infeasible.
- **Same pair (duplicate salt):** Calling `create_pair` for an already deployed pair in either `(A, B)` or `(B, A)` order produces the exact same canonical salt. `Factory::create_pair` checks `storage::get_pair(&env, token_0, token_1)` before invoking `deployer().with_current_contract(salt)` and reverts with `FactoryError::PairExists`, leaving `pair_count`, `pair_list`, and `get_pair` mappings untouched (no dangling storage).
