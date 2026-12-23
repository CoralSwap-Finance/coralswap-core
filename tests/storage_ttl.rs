//! Storage TTL extension and expiry edge cases (issue #215).
//!
//! Runs against the release WASM, like `integration.rs`, so ledger expiry and
//! the cost figures come from the contracts as deployed. Ledger time is moved
//! forward with `env.ledger()`; nothing here extends the pair's own state from
//! the outside unless a test says so.
//!
//! Covered storage:
//! - **Instance** (pair config, reserves, fee/oracle state): extended by every
//!   state-changing entry point once its TTL drops below
//!   `INSTANCE_TTL_THRESHOLD`, back out to `INSTANCE_TTL_EXTEND_TO`.
//! - **Persistent** (pair `PendingLp(Address)`, LP token `Balance(Address)`):
//!   extended to `LP_PERSISTENT_EXTEND_TO` on every write.
//!
//! Build the WASM first:
//! `cargo build --workspace --exclude coralswap-fuzz --exclude coralswap-integration-tests --release --target wasm32v1-none`

#![cfg(test)]
#![allow(deprecated)]

use soroban_sdk::{
    contractclient,
    testutils::{
        storage::{Instance as _, Persistent as _},
        Address as _, Ledger,
    },
    token::{StellarAssetClient, TokenClient},
    Address, Bytes, BytesN, Env, Symbol, Vec,
};
use std::{fs, path::PathBuf, vec::Vec as StdVec};

#[contractclient(name = "FactoryClient")]
pub trait FactoryInterface {
    fn initialize(
        env: Env,
        signers: Vec<Address>,
        pair_wasm_hash: BytesN<32>,
        concentrated_pair_wasm_hash: BytesN<32>,
        lp_token_wasm_hash: BytesN<32>,
        fee_to_setter: Address,
    );
    fn create_pair(env: Env, token_a: Address, token_b: Address) -> Address;
}

#[contractclient(name = "PairClient")]
pub trait PairInterface {
    fn mint(env: Env, to: Address) -> i128;
    fn swap(env: Env, amount_a_out: i128, amount_b_out: i128, to: Address);
    fn sync(env: Env);
    fn deposit_lp(env: Env, from: Address, amount: i128);
    fn pending_lp(env: Env, who: Address) -> i128;
    fn get_reserves(env: Env) -> (i128, i128, u64);
    fn lp_token(env: Env) -> Address;
    fn get_current_fee_bps(env: Env) -> u32;
}

// TTL policy, mirrored from `contracts/shared/src/lib.rs` (this crate links
// only soroban-sdk, like `integration.rs`). A change there that is not made
// here fails the tests below, which is the point.
/// Instance TTL is extended once it falls below this (~3.5 days).
const INSTANCE_TTL_THRESHOLD: u32 = 60_480;
/// ...back out to this (~7 days).
const INSTANCE_TTL_EXTEND_TO: u32 = 120_960;
/// LP persistent entries are extended once below this (~30 days).
const LP_PERSISTENT_THRESHOLD: u32 = 518_400;
/// ...back out to this (~60 days).
const LP_PERSISTENT_EXTEND_TO: u32 = 1_036_800;

/// Far beyond every policy in `coralswap_shared`, so a test is never limited by
/// the network maximum.
const MAX_ENTRY_TTL: u32 = 10_000_000;
/// TTL given to the uploaded code and to the contracts a test does not examine.
/// Operators extend code separately (`ExtendFootprintTTLOp`); here it keeps the
/// test about the pair's and LP token's own state.
const DEPENDENCY_TTL: u32 = MAX_ENTRY_TTL - 1;
const DEPOSIT: i128 = 1_000_000;
const SWAP_IN: i128 = 10_000;

fn load_wasm(file_name: &str) -> StdVec<u8> {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("tests crate must be inside the workspace")
        .join("target");
    for path in [
        base.join("wasm32-unknown-unknown/release").join(file_name),
        base.join("wasm32v1-none/release").join(file_name),
    ] {
        if let Ok(bytes) = fs::read(&path) {
            return bytes;
        }
    }
    panic!("failed to read test wasm artifact {file_name}; build the release wasm first");
}

struct Pool {
    env: Env,
    factory: Address,
    pair: Address,
    lp_token: Address,
    token_a: Address,
    token_b: Address,
    user: Address,
}

impl Pool {
    fn pair(&self) -> PairClient<'_> {
        PairClient::new(&self.env, &self.pair)
    }

    /// Move the ledger forward. Code entries and the contracts that are not
    /// under test are kept alive; the pair's instance and every persistent
    /// entry decay exactly as on-chain.
    fn advance(&self, ledgers: u32) {
        self.env.ledger().with_mut(|li| li.sequence_number += ledgers);
        let deployer = self.env.deployer();
        for contract in [&self.factory, &self.pair, &self.lp_token] {
            deployer.extend_ttl_for_code(contract.clone(), DEPENDENCY_TTL, DEPENDENCY_TTL);
        }
        for contract in [&self.factory, &self.token_a, &self.token_b] {
            deployer.extend_ttl_for_contract_instance(
                contract.clone(),
                DEPENDENCY_TTL,
                DEPENDENCY_TTL,
            );
        }
    }

    /// Swap `SWAP_IN` of token A for the exact constant-product output.
    fn swap(&self) -> i128 {
        let pair = self.pair();
        let (reserve_a, reserve_b, _) = pair.get_reserves();
        let fee_bps = pair.get_current_fee_bps() as i128;
        let in_with_fee = SWAP_IN * (10_000 - fee_bps);
        let out = in_with_fee * reserve_b / (reserve_a * 10_000 + in_with_fee);
        StellarAssetClient::new(&self.env, &self.token_a).mint(&self.user, &SWAP_IN);
        TokenClient::new(&self.env, &self.token_a).transfer(&self.user, &self.pair, &SWAP_IN);
        pair.swap(&0, &out, &self.user);
        out
    }

    /// Remaining TTL of the pair's instance storage, read the way RPC reports it.
    fn instance_ttl(&self) -> u32 {
        self.env.as_contract(&self.pair, || self.env.storage().instance().get_ttl())
    }

    /// TTL of one of the pair's persistent entries.
    fn pair_persistent_ttl(&self, key: &(Symbol, Address)) -> u32 {
        self.env.as_contract(&self.pair, || self.env.storage().persistent().get_ttl(key))
    }

    /// TTL of one of the LP token's persistent entries.
    fn lp_persistent_ttl(&self, key: &(Symbol, Address)) -> u32 {
        self.env.as_contract(&self.lp_token, || self.env.storage().persistent().get_ttl(key))
    }

    /// `DataKey::PendingLp(who)`: a `#[contracttype]` tuple variant is stored as
    /// `Vec[Symbol(variant), field]`, which is what this tuple encodes to.
    fn pending_lp_key(&self, who: &Address) -> (Symbol, Address) {
        (Symbol::new(&self.env, "PendingLp"), who.clone())
    }

    /// `LpTokenKey::Balance(who)`, encoded the same way.
    fn lp_balance_key(&self, who: &Address) -> (Symbol, Address) {
        (Symbol::new(&self.env, "Balance"), who.clone())
    }
}

/// Factory, pair and LP token from the release WASM, seeded with a 1:1 pool.
fn setup() -> Pool {
    let env = Env::default();
    // BLANKET MOCK (issue #314): TTL behaviour only; authorization is covered
    // by the per-contract `auth_matrix` modules.
    env.mock_all_auths_allowing_non_root_auth();
    env.ledger().with_mut(|li| {
        li.sequence_number = 1_000;
        li.max_entry_ttl = MAX_ENTRY_TTL;
    });

    let admin = Address::generate(&env);
    let user = Address::generate(&env);
    let token_a = env.register_stellar_asset_contract_v2(admin.clone()).address();
    let token_b = env.register_stellar_asset_contract_v2(admin).address();
    let (token_a, token_b) =
        if token_a < token_b { (token_a, token_b) } else { (token_b, token_a) };

    let factory = env.register_contract_wasm(
        None,
        Bytes::from_slice(&env, &load_wasm("coralswap_factory.wasm")),
    );
    let pair_hash = env
        .deployer()
        .upload_contract_wasm(Bytes::from_slice(&env, &load_wasm("coralswap_pair.wasm")));
    let lp_hash = env
        .deployer()
        .upload_contract_wasm(Bytes::from_slice(&env, &load_wasm("coralswap_lp_token.wasm")));
    let factory_client = FactoryClient::new(&env, &factory);
    let signers = Vec::from_array(
        &env,
        [Address::generate(&env), Address::generate(&env), Address::generate(&env)],
    );
    // The fee_to_setter must be one of the signers.
    let fee_to_setter = signers.get(0).unwrap();
    factory_client.initialize(&signers, &pair_hash, &pair_hash, &lp_hash, &fee_to_setter);
    let pair = factory_client.create_pair(&token_a, &token_b);
    let lp_token = PairClient::new(&env, &pair).lp_token();

    let pool = Pool { env, factory, pair, lp_token, token_a, token_b, user };
    pool.advance(0);

    for token in [&pool.token_a, &pool.token_b] {
        StellarAssetClient::new(&pool.env, token).mint(&pool.user, &DEPOSIT);
        TokenClient::new(&pool.env, token).transfer(&pool.user, &pool.pair, &DEPOSIT);
    }
    pool.pair().mint(&pool.user);
    pool
}

/// Ledgers to advance so the instance TTL sits one below the extension threshold.
const BELOW_THRESHOLD: u32 = INSTANCE_TTL_EXTEND_TO - INSTANCE_TTL_THRESHOLD + 1;

// ── Instance storage ─────────────────────────────────────────────────────────

#[test]
fn initialize_and_mint_leave_instance_at_full_ttl() {
    let pool = setup();
    assert_eq!(pool.instance_ttl(), INSTANCE_TTL_EXTEND_TO);
}

#[test]
fn views_do_not_extend_instance_ttl() {
    let pool = setup();
    pool.advance(BELOW_THRESHOLD);
    let before = pool.instance_ttl();
    assert_eq!(before, INSTANCE_TTL_THRESHOLD - 1);
    pool.pair().get_reserves();
    pool.pair().get_current_fee_bps();
    assert_eq!(pool.instance_ttl(), before, "read-only calls must not pay for a TTL bump");
}

#[test]
fn swap_extends_instance_ttl_once_below_threshold_and_keeps_state() {
    let pool = setup();
    let (reserve_a, reserve_b, _) = pool.pair().get_reserves();

    pool.advance(BELOW_THRESHOLD);
    assert_eq!(pool.instance_ttl(), INSTANCE_TTL_THRESHOLD - 1);
    assert_eq!(pool.pair().get_reserves().0, reserve_a, "state survives up to the threshold");

    let out = pool.swap();
    assert_eq!(pool.instance_ttl(), INSTANCE_TTL_EXTEND_TO, "swap bumps the TTL implicitly");
    let (after_a, after_b, _) = pool.pair().get_reserves();
    assert_eq!(after_a, reserve_a + SWAP_IN);
    assert_eq!(after_b, reserve_b - out);
}

#[test]
fn swap_above_threshold_leaves_ttl_alone() {
    let pool = setup();
    pool.advance(1_000);
    let before = pool.instance_ttl();
    assert!(before > INSTANCE_TTL_THRESHOLD);
    pool.swap();
    assert_eq!(pool.instance_ttl(), before, "no bump (and no rent) while above the threshold");
}

#[test]
fn sync_is_a_permissionless_ttl_keepalive() {
    let pool = setup();
    pool.advance(BELOW_THRESHOLD);
    pool.pair().sync();
    assert_eq!(pool.instance_ttl(), INSTANCE_TTL_EXTEND_TO);
}

#[test]
fn regular_swaps_keep_the_pool_alive_far_past_its_first_expiry() {
    let pool = setup();
    let mut expected_a = pool.pair().get_reserves().0;
    let mut elapsed = 0u32;
    while elapsed <= 5 * INSTANCE_TTL_EXTEND_TO {
        pool.advance(BELOW_THRESHOLD);
        elapsed += BELOW_THRESHOLD;
        pool.swap();
        expected_a += SWAP_IN;
        assert_eq!(pool.instance_ttl(), INSTANCE_TTL_EXTEND_TO);
    }
    assert_eq!(pool.pair().get_reserves().0, expected_a, "no swap was lost to expiry");
}

#[test]
fn instance_state_is_still_readable_on_its_last_live_ledger() {
    let pool = setup();
    let reserves = pool.pair().get_reserves();
    pool.advance(INSTANCE_TTL_EXTEND_TO);
    assert_eq!(pool.instance_ttl(), 0);
    assert_eq!(pool.pair().get_reserves(), reserves);
    pool.swap();
    assert_eq!(pool.instance_ttl(), INSTANCE_TTL_EXTEND_TO, "a swap on the last ledger rescues it");
}

#[test]
fn idle_pool_instance_is_archived_then_restored_at_the_network_minimum() {
    let pool = setup();
    let reserves = pool.pair().get_reserves();

    // Nobody touches the pool for longer than its TTL. Since protocol 23 an
    // expired instance is archived, not deleted: the next call restores it
    // (paying restore rent on-chain), so the reserves are intact...
    pool.advance(INSTANCE_TTL_EXTEND_TO + 1);
    assert_eq!(pool.pair().get_reserves(), reserves, "archived state is restored, not lost");

    // ...but only at the network minimum TTL, not the pool's policy. A view
    // does not extend it; the next state-changing call does.
    let min_ttl = pool.env.ledger().get().min_persistent_entry_ttl;
    assert_eq!(pool.instance_ttl(), min_ttl - 1);
    assert!(pool.instance_ttl() < INSTANCE_TTL_THRESHOLD);
    pool.swap();
    assert_eq!(pool.instance_ttl(), INSTANCE_TTL_EXTEND_TO);
}

#[test]
fn explicit_extend_ttl_prevents_data_loss() {
    let pool = setup();
    let reserves = pool.pair().get_reserves();
    pool.advance(INSTANCE_TTL_EXTEND_TO - 1);
    // What a keeper does with ExtendFootprintTTLOp on the pair's footprint.
    pool.env.deployer().extend_ttl_for_contract_instance(
        pool.pair.clone(),
        INSTANCE_TTL_EXTEND_TO,
        INSTANCE_TTL_EXTEND_TO,
    );
    pool.advance(INSTANCE_TTL_EXTEND_TO - 1);
    assert_eq!(pool.pair().get_reserves(), reserves, "the extension kept every reserve");
}

// ── Persistent storage ───────────────────────────────────────────────────────

/// Advance `total` ledgers in instance-safe steps, syncing the pair so its
/// instance stays alive while the persistent entry under test decays untouched.
fn advance_keeping_instance(pool: &Pool, total: u32) {
    let mut left = total;
    while left > 0 {
        let step = left.min(BELOW_THRESHOLD);
        pool.advance(step);
        pool.pair().sync();
        // The LP token's instance is not under test here.
        pool.env.deployer().extend_ttl_for_contract_instance(
            pool.lp_token.clone(),
            DEPENDENCY_TTL,
            DEPENDENCY_TTL,
        );
        left -= step;
    }
}

#[test]
fn pending_lp_entry_is_extended_on_write_and_survives_decay() {
    let pool = setup();
    let key = pool.pending_lp_key(&pool.user);
    pool.pair().deposit_lp(&pool.user, &1_000);
    assert_eq!(pool.pair_persistent_ttl(&key), LP_PERSISTENT_EXTEND_TO);

    let decay = LP_PERSISTENT_EXTEND_TO - LP_PERSISTENT_THRESHOLD + 1;
    advance_keeping_instance(&pool, decay);
    assert_eq!(pool.pair_persistent_ttl(&key), LP_PERSISTENT_THRESHOLD - 1);
    assert_eq!(pool.pair().pending_lp(&pool.user), 1_000, "value intact after decay");

    pool.pair().deposit_lp(&pool.user, &500);
    assert_eq!(pool.pair_persistent_ttl(&key), LP_PERSISTENT_EXTEND_TO);
    assert_eq!(pool.pair().pending_lp(&pool.user), 1_500);
}

#[test]
fn lp_balance_entry_is_extended_once_below_threshold() {
    let pool = setup();
    let key = pool.lp_balance_key(&pool.user);
    assert_eq!(pool.lp_persistent_ttl(&key), LP_PERSISTENT_EXTEND_TO);

    // Above the threshold a write leaves the TTL alone (no rent paid).
    advance_keeping_instance(&pool, 100_000);
    pool.pair().deposit_lp(&pool.user, &1_000);
    assert_eq!(pool.lp_persistent_ttl(&key), LP_PERSISTENT_EXTEND_TO - 100_000);

    // Below it, the next write extends the balance back out to the policy.
    advance_keeping_instance(
        &pool,
        LP_PERSISTENT_EXTEND_TO - LP_PERSISTENT_THRESHOLD + 1 - 100_000,
    );
    assert_eq!(pool.lp_persistent_ttl(&key), LP_PERSISTENT_THRESHOLD - 1);
    pool.pair().deposit_lp(&pool.user, &1_000);
    assert_eq!(pool.lp_persistent_ttl(&key), LP_PERSISTENT_EXTEND_TO);
    assert_eq!(pool.pair().pending_lp(&pool.user), 2_000, "both deposits recorded");
}

#[test]
fn ttl_policy_is_internally_consistent() {
    assert!(INSTANCE_TTL_THRESHOLD < INSTANCE_TTL_EXTEND_TO);
    assert!(LP_PERSISTENT_THRESHOLD < LP_PERSISTENT_EXTEND_TO);
    // A position must not outlive the pool it belongs to by policy: persistent
    // LP entries are kept at least as long as the instance that indexes them.
    assert!(LP_PERSISTENT_THRESHOLD >= INSTANCE_TTL_EXTEND_TO);
}

// ── Cost of the extension ────────────────────────────────────────────────────

#[test]
fn ttl_extension_cost_is_measured_and_bounded() {
    // Same swap twice: once above the threshold (no bump), once below (bump).
    let pool = setup();
    pool.advance(1_000);
    pool.swap();
    let plain = pool.env.cost_estimate().resources();
    let plain_fee = pool.env.cost_estimate().fee();

    let pool = setup();
    pool.advance(BELOW_THRESHOLD);
    pool.swap();
    let bumped = pool.env.cost_estimate().resources();
    let bumped_fee = pool.env.cost_estimate().fee();

    println!("swap, no TTL bump: {plain:#?}\n{plain_fee:#?}");
    println!("swap, with TTL bump: {bumped:#?}\n{bumped_fee:#?}");

    let extra_instructions = bumped.instructions.saturating_sub(plain.instructions);
    let extra_fee = bumped_fee.total.saturating_sub(plain_fee.total);
    println!("TTL bump adds {extra_instructions} instructions and {extra_fee} stroops");

    // The bump writes TTL entries only: no extra data writes, no extra events,
    // and a compute overhead under 1% of the swap.
    assert_eq!(bumped.write_entries, plain.write_entries, "a bump must not add data writes");
    assert_eq!(bumped.contract_events_size_bytes, plain.contract_events_size_bytes);
    assert!(
        extra_instructions * 100 < plain.instructions,
        "bump adds {extra_instructions} instructions to a {} instruction swap",
        plain.instructions
    );
    // What the bump does cost is rent: the instance (and the code it points
    // to) gets ~60k more ledgers. Measured with the test host's default fee
    // config at 845,305 stroops, paid by one swap every ~3.5 days. The bound
    // leaves headroom but trips if instance storage grows a lot.
    assert_eq!(plain_fee.persistent_entry_rent, 0, "no rent while above the threshold");
    assert!(bumped.persistent_entry_rent_bumps > 0);
    assert!(extra_fee < 1_500_000, "bump costs {extra_fee} stroops");
}
