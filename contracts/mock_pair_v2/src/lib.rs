#![no_std]

//! Test-only stand-in for a rotated Pair WASM. It is interface-compatible with
//! the factory's `PairInterface` and reports `version() == 2` plus a `marker()`
//! event, so upgrade-ordering tests can tell code deployed from a rotated hash
//! apart from the real Pair contract without shipping test hooks in production.

use soroban_sdk::{contract, contracterror, contractimpl, symbol_short, Address, Env, Symbol};

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum MockPairError {
    NotSupported = 1,
}

const FACTORY: Symbol = symbol_short!("factory");
const TOKEN_A: Symbol = symbol_short!("token_a");
const TOKEN_B: Symbol = symbol_short!("token_b");
const LP_TOKEN: Symbol = symbol_short!("lp_token");

#[contract]
pub struct MockPairV2;

#[contractimpl]
impl MockPairV2 {
    pub fn initialize(
        env: Env,
        factory: Address,
        token_a: Address,
        token_b: Address,
        lp_token: Address,
    ) -> Result<(), MockPairError> {
        env.storage().instance().set(&FACTORY, &factory);
        env.storage().instance().set(&TOKEN_A, &token_a);
        env.storage().instance().set(&TOKEN_B, &token_b);
        env.storage().instance().set(&LP_TOKEN, &lp_token);
        Ok(())
    }

    pub fn lp_token(env: Env) -> Address {
        env.storage().instance().get(&LP_TOKEN).unwrap()
    }

    pub fn version(_env: Env) -> u32 {
        2
    }

    /// Emits a version-specific marker event and returns its tag.
    pub fn marker(env: Env) -> Symbol {
        env.events().publish((symbol_short!("pair_v2"),), ());
        symbol_short!("v2")
    }

    pub fn set_lp_token_paused(_env: Env, _paused: bool) {}

    pub fn set_stale_threshold(_env: Env, _threshold: u32) {}

    pub fn is_lp_token_paused(_env: Env) -> bool {
        false
    }

    pub fn set_frozen(_env: Env, _frozen: bool) -> Result<(), MockPairError> {
        Ok(())
    }
}
