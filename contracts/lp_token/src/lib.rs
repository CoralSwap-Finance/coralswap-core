//! SEP-41 Liquidity Pool Token implementation for CoralSwap.
//!
//! This contract provides a standard-compliant LP token that can be
//! minted/burned by the authorized CoralSwap Pair contract.
//!
//! SAC / SEP-41 parity (issue 392):
//! - Metadata (decimals/name/symbol) is stored under a single Metadata key
//!   holding TokenMetadata{decimals,name,symbol}. Reads match SAC expectations:
//!   decimals/name/symbol return the pair-derived values written at init
//!   (defaults 7 / Coral LP / CLP, see coralswap-shared). Getters are
//!   fail-closed (NotInitialized) instead of trapping, which is stricter than SAC.
//! - admin() view plus set_admin() alias are provided for SAC parity alongside
//!   the legacy admin_transfer() entrypoint.
//! - burn_from() is provided for SAC-style allowance-based burns; pair flows
//!   continue to use burn() after holding LP.
//! - Decimals default to 7 to match SAC Stellar-asset precision. Custom
//!   decimals are validated to 0..=18 and name/symbol to 1..32 chars.

#![no_std]

mod errors;
mod storage;

use errors::LpTokenError;
use soroban_sdk::{contract, contractimpl, xdr::ToXdr, Address, Bytes, BytesN, Env, String};
use storage::{AllowanceEntry, LpTokenKey, TokenMetadata};

// Shared LP persistent TTL policy (issue #390). See coralswap-shared for cadence math.
use coralswap_shared::{
    extend_lp_instance_ttl, LP_PERSISTENT_EXTEND_TO as TTL_EXTEND_TO,
    LP_PERSISTENT_THRESHOLD as TTL_THRESHOLD,
};

#[contract]
pub struct LpToken;

// `deprecated`: Events::publish is superseded by the #[contractevent] macro;
// migration pending.
#[allow(deprecated)]
#[contractimpl]
impl LpToken {
    /// Initialize the LP token with metadata and admin
    /// Can only be called once
    pub fn initialize(
        env: Env,
        admin: Address,
        decimals: u32,
        name: String,
        symbol: String,
    ) -> Result<(), LpTokenError> {
        // Check if already initialized
        if env.storage().instance().has(&LpTokenKey::Admin) {
            return Err(LpTokenError::AlreadyInitialized);
        }

        // SAC-parity metadata validation (issue 392, 396): decimals 0..=18,
        // name/symbol 1..32 chars.
        if decimals > 18 {
            return Err(LpTokenError::InvalidMetadata);
        }

        // Backward compatibility: use provided init params if non-empty;
        // fallback to shared defaults if empty.
        let effective_name =
            if name.is_empty() { String::from_str(&env, coralswap_shared::LP_NAME) } else { name };
        let effective_symbol = if symbol.is_empty() {
            String::from_str(&env, coralswap_shared::LP_SYMBOL)
        } else {
            symbol
        };

        if effective_name.len() > 32 || effective_symbol.len() > 32 {
            return Err(LpTokenError::InvalidMetadata);
        }

        // Store admin
        env.storage().instance().set(&LpTokenKey::Admin, &admin);

        // Store metadata
        let metadata = TokenMetadata { decimals, name: effective_name, symbol: effective_symbol };
        env.storage().instance().set(&LpTokenKey::Metadata, &metadata);

        // Initialize total supply to 0
        env.storage().instance().set(&LpTokenKey::TotalSupply, &0i128);

        // Initialize paused state to false
        env.storage().instance().set(&LpTokenKey::Paused, &false);

        extend_lp_instance_ttl(&env);

        Ok(())
    }

    /// Returns the current admin (SAC parity view, issue 392).
    pub fn admin(env: Env) -> Result<Address, LpTokenError> {
        env.storage().instance().get(&LpTokenKey::Admin).ok_or(LpTokenError::NotInitialized)
    }

    /// Transfer admin role to a new address
    /// Only callable by current admin
    pub fn admin_transfer(env: Env, new_admin: Address) -> Result<(), LpTokenError> {
        // Get current admin and require authorization
        let old_admin: Address =
            env.storage().instance().get(&LpTokenKey::Admin).ok_or(LpTokenError::NotInitialized)?;

        old_admin.require_auth();

        // Atomically update admin
        env.storage().instance().set(&LpTokenKey::Admin, &new_admin);
        extend_lp_instance_ttl(&env);

        // Emit AdminTransferred event
        env.events().publish((soroban_sdk::symbol_short!("adm_xfer"), old_admin, new_admin), ());

        Ok(())
    }

    /// SAC-style admin setter alias (issue 392). Identical semantics to
    /// admin_transfer; provided so SAC tooling calling set_admin works.
    pub fn set_admin(env: Env, new_admin: Address) -> Result<(), LpTokenError> {
        Self::admin_transfer(env, new_admin)
    }

    /// Pause the contract - blocks all token operations
    /// Only callable by admin
    ///
    /// # What "pause" means here (issue #313)
    ///
    /// `pause` is a supply-and-transfer freeze scoped to *this* token. While
    /// paused, every function that moves LP balances or changes supply returns
    /// `LpTokenError::ContractPaused`:
    ///
    /// | Function            | Blocked while paused |
    /// |---------------------|----------------------|
    /// | `transfer`          | yes                  |
    /// | `transfer_from`     | yes                  |
    /// | `mint`              | yes                  |
    /// | `burn`              | yes                  |
    /// | `burn_from`         | yes                  |
    /// | `approve` / `increase_allowance` | no (balances do not move) |
    /// | views (`balance`, `allowance`, `total_supply`, `is_paused`) | no |
    ///
    /// Because the pair mints and burns LP supply through this contract, a
    /// paused LP token also halts the pair's liquidity operations: `Pair::mint`,
    /// `Pair::mint_with_one_token`, `Pair::burn` and `Pair::burn_single_side` all
    /// refuse. The pair additionally checks this flag up front and reports
    /// `PairError::LpTokenPaused`, so callers get a typed error from the pair
    /// rather than an opaque failure from a nested call.
    ///
    /// A pause does **not** halt swaps, flash loans, or pair-level freezes; those
    /// are governed by the factory's `pause` / `freeze_pair` and by each pair's
    /// own reentrancy guard.
    ///
    /// `pause` is idempotent and reversible via `unpause`.
    pub fn pause(env: Env) -> Result<(), LpTokenError> {
        // Get admin and require authorization
        let admin: Address =
            env.storage().instance().get(&LpTokenKey::Admin).ok_or(LpTokenError::NotInitialized)?;

        admin.require_auth();

        // Set paused state
        env.storage().instance().set(&LpTokenKey::Paused, &true);
        extend_lp_instance_ttl(&env);

        // Emit Paused event
        env.events().publish((soroban_sdk::symbol_short!("paused"), admin), ());

        Ok(())
    }

    /// Unpause the contract - restores token operations
    /// Only callable by admin
    pub fn unpause(env: Env) -> Result<(), LpTokenError> {
        // Get admin and require authorization
        let admin: Address =
            env.storage().instance().get(&LpTokenKey::Admin).ok_or(LpTokenError::NotInitialized)?;

        admin.require_auth();

        // Set paused state
        env.storage().instance().set(&LpTokenKey::Paused, &false);
        extend_lp_instance_ttl(&env);

        // Emit Unpaused event
        env.events().publish((soroban_sdk::symbol_short!("unpaused"), admin), ());

        Ok(())
    }

    /// Check if contract is paused
    pub fn is_paused(env: Env) -> bool {
        env.storage().instance().get(&LpTokenKey::Paused).unwrap_or(false)
    }

    /// Get the allowance for spender to transfer from `from`
    pub fn allowance(env: Env, from: Address, spender: Address) -> i128 {
        let key = LpTokenKey::Allowance(from, spender);

        if let Some(allowance_entry) =
            env.storage().persistent().get::<LpTokenKey, AllowanceEntry>(&key)
        {
            // Check if allowance has expired
            if allowance_entry.expiration_ledger <= env.ledger().sequence() {
                return 0;
            }
            allowance_entry.amount
        } else {
            0
        }
    }

    /// Get the current permit nonce for an owner
    pub fn nonce(env: Env, owner: Address) -> u64 {
        env.storage().persistent().get::<LpTokenKey, u64>(&LpTokenKey::Nonce(owner)).unwrap_or(0)
    }

    /// Approve spender via off-chain signature (SEP-41 permit)
    pub fn permit(
        env: Env,
        owner: Address,
        spender: Address,
        amount: i128,
        deadline: u32,
        signature: BytesN<64>,
    ) -> Result<(), LpTokenError> {
        let current_ledger = env.ledger().sequence();
        if current_ledger > deadline {
            return Err(LpTokenError::PermitExpired);
        }
        if deadline > current_ledger.saturating_add(env.storage().max_ttl()) {
            return Err(LpTokenError::InvalidExpiration);
        }

        let nonce = Self::nonce(env.clone(), owner.clone());
        let digest = Self::permit_digest(&env, &owner, &spender, amount, nonce, deadline);

        // Verify the ed25519 signature. The SDK's ed25519_verify takes
        // (public_key: &BytesN<32>, message: &Bytes, signature: &BytesN<64>)
        // and panics on failure — there is no bool return value.
        // We convert the owner address to its raw 32-byte public key and then
        // verify; any mismatch causes the transaction to abort.
        let pk_bytes: BytesN<32> = owner
            .clone()
            .to_xdr(&env)
            .slice(..32)
            .try_into()
            .map_err(|_| LpTokenError::InvalidSignature)?;

        let digest_bytes: Bytes = digest.into();
        env.crypto().ed25519_verify(&pk_bytes, &digest_bytes, &signature);

        Self::apply_permit(&env, &owner, &spender, amount, deadline);

        Ok(())
    }

    fn apply_permit(env: &Env, owner: &Address, spender: &Address, amount: i128, deadline: u32) {
        let nonce = Self::nonce(env.clone(), owner.clone());
        let key = LpTokenKey::Allowance(owner.clone(), spender.clone());
        let allowance_entry = AllowanceEntry { amount, expiration_ledger: deadline };
        env.storage().persistent().set(&key, &allowance_entry);

        let ledgers_to_live = deadline.saturating_sub(env.ledger().sequence());
        env.storage().persistent().extend_ttl(&key, ledgers_to_live, ledgers_to_live);

        let nonce_key = LpTokenKey::Nonce(owner.clone());
        env.storage().persistent().set(&nonce_key, &(nonce + 1));
        env.storage().persistent().extend_ttl(&nonce_key, TTL_THRESHOLD, TTL_EXTEND_TO);
        extend_lp_instance_ttl(env);
    }

    fn permit_digest(
        env: &Env,
        owner: &Address,
        spender: &Address,
        amount: i128,
        nonce: u64,
        deadline: u32,
    ) -> BytesN<32> {
        let mut data = Bytes::new(env);
        data.append(&owner.clone().to_xdr(env));
        data.append(&spender.clone().to_xdr(env));
        data.append(&Bytes::from_slice(env, &amount.to_be_bytes()));
        data.append(&Bytes::from_slice(env, &nonce.to_be_bytes()));
        data.append(&Bytes::from_slice(env, &deadline.to_be_bytes()));
        env.crypto().sha256(&data).into()
    }

    /// Set allowance for spender to transfer from `from`
    /// Requires authorization from `from`
    pub fn approve(
        env: Env,
        from: Address,
        spender: Address,
        amount: i128,
        expiration_ledger: u32,
    ) -> Result<(), LpTokenError> {
        // Require authorization from the `from` address
        from.require_auth();

        // Validate expiration ledger (unless setting to 0)
        if amount != 0 {
            let current_ledger = env.ledger().sequence();
            if expiration_ledger <= current_ledger
                || expiration_ledger > current_ledger.saturating_add(env.storage().max_ttl())
            {
                return Err(LpTokenError::InvalidExpiration);
            }
        }

        let key = LpTokenKey::Allowance(from.clone(), spender.clone());

        if amount == 0 {
            // Remove allowance if amount is 0
            env.storage().persistent().remove(&key);
        } else {
            let allowance_entry = AllowanceEntry { amount, expiration_ledger };
            env.storage().persistent().set(&key, &allowance_entry);

            // Set TTL for the allowance entry
            let ledgers_to_live = expiration_ledger.saturating_sub(env.ledger().sequence());
            env.storage().persistent().extend_ttl(&key, ledgers_to_live, ledgers_to_live);
        }

        // Emit approve event
        env.events().publish(
            (soroban_sdk::symbol_short!("approve"), from, spender),
            (amount, expiration_ledger),
        );
        extend_lp_instance_ttl(&env);

        Ok(())
    }

    /// Get the balance of an address
    pub fn balance(env: Env, id: Address) -> i128 {
        let key = LpTokenKey::Balance(id);
        let balance: i128 = env.storage().persistent().get(&key).unwrap_or(0);

        // Proactively extend TTL if balance exists
        if balance > 0 {
            env.storage().persistent().extend_ttl(&key, TTL_THRESHOLD, TTL_EXTEND_TO);
        }

        balance
    }

    /// Transfer tokens from `from` to `to`
    /// Requires authorization from `from`
    pub fn transfer(
        env: Env,
        from: Address,
        to: Address,
        amount: i128,
    ) -> Result<(), LpTokenError> {
        // Check if paused
        if Self::is_paused(env.clone()) {
            return Err(LpTokenError::ContractPaused);
        }

        // Require authorization from the `from` address
        from.require_auth();

        // Perform the transfer
        Self::transfer_internal(&env, &from, &to, amount)?;
        extend_lp_instance_ttl(&env);

        Ok(())
    }

    /// Transfer tokens from `from` to `to` using spender's allowance.
    /// Requires authorization from `spender`.
    ///
    /// # Self-Spend Semantics (issue #386)
    /// When `spender == from` (self-spend), the owner is transferring their own funds
    /// directly. Since `spender.require_auth()` validates the owner's own authorization,
    /// allowance checking and decrementing are bypassed as a gas optimization (behaving
    /// identically to [`transfer`](Self::transfer)). No allowance is required or consumed.
    ///
    /// When `spender != from`, `spender` must hold a valid, non-expired allowance of at
    /// least `amount` granted by `from`. The allowance is decremented by `amount`.
    pub fn transfer_from(
        env: Env,
        spender: Address,
        from: Address,
        to: Address,
        amount: i128,
    ) -> Result<(), LpTokenError> {
        // Check if paused
        if Self::is_paused(env.clone()) {
            return Err(LpTokenError::ContractPaused);
        }

        // Require authorization from the spender
        spender.require_auth();

        // Check and deduct allowance only when spender != from (issue #386)
        if spender != from {
            Self::spend_allowance(&env, &from, &spender, amount)?;
        }

        // Perform the transfer
        Self::transfer_internal(&env, &from, &to, amount)?;
        extend_lp_instance_ttl(&env);

        Ok(())
    }

    /// Mint new tokens to an address
    /// Only callable by admin (pair contract)
    ///
    /// Issue #349: Bounded to prevent unlimited emission attacks
    pub fn mint(env: Env, to: Address, amount: i128) -> Result<(), LpTokenError> {
        // Check if paused
        if Self::is_paused(env.clone()) {
            return Err(LpTokenError::ContractPaused);
        }

        // Get admin and require authorization
        let admin: Address =
            env.storage().instance().get(&LpTokenKey::Admin).ok_or(LpTokenError::NotInitialized)?;

        admin.require_auth();

        // Issue #349: Bound mint amount per call to prevent atomic supply inflation attacks.
        // Maximum LP tokens that can be minted in a single call (10^18).
        const MAX_MINT_PER_CALL: i128 = 1_000_000_000_000_000_000;
        if amount > MAX_MINT_PER_CALL {
            return Err(LpTokenError::MintAmountTooLarge);
        }

        // Increase balance
        let balance_key = LpTokenKey::Balance(to.clone());
        let current_balance: i128 = env.storage().persistent().get(&balance_key).unwrap_or(0);
        let new_balance = current_balance.checked_add(amount).ok_or(LpTokenError::Overflow)?;
        Self::write_balance(env.storage(), &balance_key, new_balance);

        // Increase total supply
        let total_supply: i128 =
            env.storage().instance().get(&LpTokenKey::TotalSupply).unwrap_or(0);
        let new_total_supply = total_supply.checked_add(amount).ok_or(LpTokenError::Overflow)?;

        // Issue #349: Bound total supply to prevent long-term supply inflation.
        // Maximum total supply (10^27). SAC tokens use i128 but realistic supply shouldn't exceed this.
        const MAX_TOTAL_SUPPLY: i128 = 1_000_000_000_000_000_000_000_000_000;
        if new_total_supply > MAX_TOTAL_SUPPLY {
            return Err(LpTokenError::TotalSupplyExceeded);
        }

        env.storage().instance().set(&LpTokenKey::TotalSupply, &new_total_supply);

        // Emit mint event
        env.events().publish((soroban_sdk::symbol_short!("mint"), admin, to), amount);
        extend_lp_instance_ttl(&env);

        Ok(())
    }

    /// Burn tokens from an address
    /// Requires authorization from `from`
    pub fn burn(env: Env, from: Address, amount: i128) -> Result<(), LpTokenError> {
        // Check if paused
        if Self::is_paused(env.clone()) {
            return Err(LpTokenError::ContractPaused);
        }

        // Require authorization from the `from` address
        from.require_auth();

        // Decrease balance
        let balance_key = LpTokenKey::Balance(from.clone());
        let current_balance: i128 = env.storage().persistent().get(&balance_key).unwrap_or(0);

        if current_balance < amount {
            return Err(LpTokenError::InsufficientBalance);
        }

        let new_balance = current_balance - amount;
        Self::write_balance(env.storage(), &balance_key, new_balance);

        // Decrease total supply
        let total_supply: i128 =
            env.storage().instance().get(&LpTokenKey::TotalSupply).unwrap_or(0);
        let new_total_supply =
            total_supply.checked_sub(amount).ok_or(LpTokenError::InsufficientBalance)?;
        env.storage().instance().set(&LpTokenKey::TotalSupply, &new_total_supply);

        // Emit burn event
        env.events().publish((soroban_sdk::symbol_short!("burn"), from), amount);
        extend_lp_instance_ttl(&env);

        Ok(())
    }

    /// Burn via allowance (SAC parity, issue 392).
    /// spender must authorize and hold sufficient allowance from holder.
    pub fn burn_from(
        env: Env,
        spender: Address,
        from: Address,
        amount: i128,
    ) -> Result<(), LpTokenError> {
        if Self::is_paused(env.clone()) {
            return Err(LpTokenError::ContractPaused);
        }
        spender.require_auth();
        Self::spend_allowance(&env, &from, &spender, amount)?;
        let balance_key = LpTokenKey::Balance(from.clone());
        let current_balance: i128 = env.storage().persistent().get(&balance_key).unwrap_or(0);
        if current_balance < amount {
            return Err(LpTokenError::InsufficientBalance);
        }
        let new_balance = current_balance - amount;
        Self::write_balance(env.storage(), &balance_key, new_balance);
        let total_supply: i128 =
            env.storage().instance().get(&LpTokenKey::TotalSupply).unwrap_or(0);
        let new_total_supply =
            total_supply.checked_sub(amount).ok_or(LpTokenError::InsufficientBalance)?;
        env.storage().instance().set(&LpTokenKey::TotalSupply, &new_total_supply);
        env.events().publish((soroban_sdk::symbol_short!("burn"), from), amount);
        extend_lp_instance_ttl(&env);
        Ok(())
    }

    /// Get the number of decimals
    pub fn decimals(env: Env) -> Result<u32, LpTokenError> {
        let metadata: TokenMetadata = env
            .storage()
            .instance()
            .get(&LpTokenKey::Metadata)
            .ok_or(LpTokenError::NotInitialized)?;
        Ok(metadata.decimals)
    }

    /// Get the token name
    pub fn name(env: Env) -> Result<String, LpTokenError> {
        let metadata: TokenMetadata = env
            .storage()
            .instance()
            .get(&LpTokenKey::Metadata)
            .ok_or(LpTokenError::NotInitialized)?;
        Ok(metadata.name)
    }

    /// Get the token symbol
    pub fn symbol(env: Env) -> Result<String, LpTokenError> {
        let metadata: TokenMetadata = env
            .storage()
            .instance()
            .get(&LpTokenKey::Metadata)
            .ok_or(LpTokenError::NotInitialized)?;
        Ok(metadata.symbol)
    }

    /// Get the total supply
    pub fn total_supply(env: Env) -> i128 {
        env.storage().instance().get(&LpTokenKey::TotalSupply).unwrap_or(0)
    }

    // Internal helper functions

    /// Internal transfer function
    fn transfer_internal(
        env: &Env,
        from: &Address,
        to: &Address,
        amount: i128,
    ) -> Result<(), LpTokenError> {
        if amount < 0 {
            return Err(LpTokenError::InsufficientBalance);
        }

        if amount == 0 {
            return Ok(());
        }

        // Debit from sender
        let from_key = LpTokenKey::Balance(from.clone());
        let from_balance: i128 = env.storage().persistent().get(&from_key).unwrap_or(0);

        if from_balance < amount {
            return Err(LpTokenError::InsufficientBalance);
        }

        let new_from_balance = from_balance - amount;
        Self::write_balance(env.storage(), &from_key, new_from_balance);

        // Credit to receiver
        let to_key = LpTokenKey::Balance(to.clone());
        let to_balance: i128 = env.storage().persistent().get(&to_key).unwrap_or(0);
        let new_to_balance = to_balance.checked_add(amount).ok_or(LpTokenError::Overflow)?;
        Self::write_balance(env.storage(), &to_key, new_to_balance);

        // Emit transfer event
        env.events()
            .publish((soroban_sdk::symbol_short!("transfer"), from.clone(), to.clone()), amount);

        Ok(())
    }

    /// Internal function to spend allowance
    fn spend_allowance(
        env: &Env,
        from: &Address,
        spender: &Address,
        amount: i128,
    ) -> Result<(), LpTokenError> {
        let key = LpTokenKey::Allowance(from.clone(), spender.clone());

        let allowance_entry: AllowanceEntry =
            env.storage().persistent().get(&key).ok_or(LpTokenError::InsufficientAllowance)?;

        // Check if allowance has expired
        if allowance_entry.expiration_ledger <= env.ledger().sequence() {
            return Err(LpTokenError::InsufficientAllowance);
        }

        // Check if allowance is sufficient
        if allowance_entry.amount < amount {
            return Err(LpTokenError::InsufficientAllowance);
        }

        // Deduct allowance
        let new_amount = allowance_entry.amount - amount;
        if new_amount == 0 {
            env.storage().persistent().remove(&key);
        } else {
            let new_allowance_entry = AllowanceEntry {
                amount: new_amount,
                expiration_ledger: allowance_entry.expiration_ledger,
            };
            env.storage().persistent().set(&key, &new_allowance_entry);

            // Mirror `approve`: refresh the entry's TTL so the remaining
            // allowance lives to its declared deadline. Without this the entry
            // keeps whatever TTL the approve-time write left behind (capped by
            // the network max entry TTL) and can expire mid-life, silently
            // resetting a live partial allowance to zero.
            let ledgers_to_live =
                allowance_entry.expiration_ledger.saturating_sub(env.ledger().sequence());
            env.storage().persistent().extend_ttl(&key, ledgers_to_live, ledgers_to_live);
        }

        Ok(())
    }

    fn write_balance(storage: soroban_sdk::storage::Storage, key: &LpTokenKey, balance: i128) {
        if balance == 0 {
            storage.persistent().remove(key);
        } else {
            storage.persistent().set(key, &balance);
            storage.persistent().extend_ttl(key, TTL_THRESHOLD, TTL_EXTEND_TO);
        }
    }
}

#[cfg(test)]
mod test;

// ─────────────────────────────────────────────────────────────────────────
// Compile-time naming-convention checks (issue #382).
//
// Every emitted topic symbol must be lowercase snake_case and ≤ 9 chars for
// `symbol_short!` topics. The list below mirrors every literal emitted by
// this contract; update it when a symbol is added or renamed so the build
// fails if the convention is broken. See docs/NAMING_CONVENTIONS.md.
// ─────────────────────────────────────────────────────────────────────────

const fn is_convention_symbol(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if !(b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_') {
            return false;
        }
        i += 1;
    }
    true
}

const _: () = assert!(is_convention_symbol("adm_xfer"));
const _: () = assert!(is_convention_symbol("paused"));
const _: () = assert!(is_convention_symbol("unpaused"));
const _: () = assert!(is_convention_symbol("approve"));
const _: () = assert!(is_convention_symbol("mint"));
const _: () = assert!(is_convention_symbol("burn"));
const _: () = assert!(is_convention_symbol("transfer"));
