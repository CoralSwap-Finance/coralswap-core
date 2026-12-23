//! Migration-ordering skeleton for V1 -> V2 liquidity moves (issue #329).
//!
//! V2 does not exist yet, so this module pins the *ordering rules* using two
//! real V1 pairs (`old` and `new`) and a test-only `Migrator` that plays the
//! role a migration contract or router would. The state machine it implements
//! is specified in `UPGRADE.md` ("Liquidity migration"):
//!
//! ```text
//!   STAGE ──► BURN ──► FUND ──► MINT ──► VERIFY
//!   old LP    old LP   tokens   new LP   minted >= min
//!   staged    burned,  sent to  minted
//!             tokens   new pair
//!             to user
//! ```
//!
//! Every step has an explicit failure-injection point (`set_fail_at`). The
//! rules the tests enforce:
//!
//! 1. **Atomic**: the whole sequence runs in one transaction, so a failure at
//!    *any* step leaves every balance, reserve and supply exactly as before.
//! 2. **FUND and MINT never straddle a transaction.** Tokens sitting in the new
//!    pair before `mint` belong to whoever calls `mint` first.
//! 3. A failure between transactions after STAGE or BURN is recoverable: the
//!    staged LP is attributed to its owner, and burned LP has already turned
//!    into tokens in the owner's own account.
//! 4. Value is conserved: no token is created or destroyed by a migration.

use crate::{Pair, PairClient};
use coralswap_lp_token::{LpToken, LpTokenClient};
use soroban_sdk::token::{StellarAssetClient, TokenClient};
use soroban_sdk::{
    contract, contracterror, contractimpl, contracttype, testutils::Address as _, Address, Env,
    String,
};

// ── Test-only migrator ──────────────────────────────────────────────────────

const STAGE: u32 = 1;
const BURN: u32 = 2;
const FUND: u32 = 3;
const MINT: u32 = 4;
const VERIFY: u32 = 5;
const STEPS: [u32; 5] = [STAGE, BURN, FUND, MINT, VERIFY];

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum MigError {
    /// Failure injected by `set_fail_at` at the named checkpoint.
    Injected = 900,
    /// The minted LP was below the caller's floor.
    Slippage = 901,
}

#[contracttype]
enum MKey {
    FailAt,
}

#[contract]
pub struct Migrator;

fn checkpoint(env: &Env, step: u32) -> Result<(), MigError> {
    let fail_at: u32 = env.storage().instance().get(&MKey::FailAt).unwrap_or(0);
    if fail_at == step {
        return Err(MigError::Injected);
    }
    Ok(())
}

#[contractimpl]
impl Migrator {
    /// Makes the migration fail right after `step` completes (0 = never).
    pub fn set_fail_at(env: Env, step: u32) {
        env.storage().instance().set(&MKey::FailAt, &step);
    }

    /// The whole migration in one transaction, in the specified order.
    #[allow(clippy::too_many_arguments)]
    pub fn migrate(
        env: Env,
        user: Address,
        old: Address,
        new: Address,
        token_a: Address,
        token_b: Address,
        lp_amount: i128,
        min_new_lp: i128,
    ) -> Result<i128, MigError> {
        user.require_auth();
        let old = PairClient::new(&env, &old);
        let new = PairClient::new(&env, &new);

        // STAGE: attribute the user's old LP to them inside the old pair.
        old.deposit_lp(&user, &lp_amount);
        checkpoint(&env, STAGE)?;

        // BURN: redeem exactly the staged LP; the tokens go to the user.
        let (amount_a, amount_b) = old.burn(&user);
        checkpoint(&env, BURN)?;

        // FUND: send both tokens to the new pair.
        TokenClient::new(&env, &token_a).transfer(&user, &new.address, &amount_a);
        TokenClient::new(&env, &token_b).transfer(&user, &new.address, &amount_b);
        checkpoint(&env, FUND)?;

        // MINT: claim the new LP in the same transaction as FUND.
        let minted = new.mint(&user);
        checkpoint(&env, MINT)?;

        // VERIFY: the floor is checked last, so a failure reverts everything.
        if minted < min_new_lp {
            return Err(MigError::Slippage);
        }
        checkpoint(&env, VERIFY)?;
        Ok(minted)
    }
}

// ── World ───────────────────────────────────────────────────────────────────

const SEED: i128 = 1_000_000;

struct World<'a> {
    env: Env,
    token_a: Address,
    token_b: Address,
    old: PairClient<'a>,
    new: PairClient<'a>,
    old_lp: LpTokenClient<'a>,
    new_lp: LpTokenClient<'a>,
    migrator: MigratorClient<'a>,
    user: Address,
    /// The user's old LP balance before migrating.
    user_lp: i128,
}

/// Everything a migration could possibly disturb.
#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    user_old_lp: i128,
    user_new_lp: i128,
    user_a: i128,
    user_b: i128,
    old_reserves: (i128, i128),
    new_reserves: (i128, i128),
    old_held: (i128, i128),
    new_held: (i128, i128),
    old_supply: i128,
    new_supply: i128,
    old_pending: i128,
}

fn make_pair<'a>(
    env: &Env,
    token_a: &Address,
    token_b: &Address,
) -> (PairClient<'a>, LpTokenClient<'a>, Address) {
    let pair_id = env.register(Pair, ());
    let lp_id = env.register(LpToken, ());
    let lp = LpTokenClient::new(env, &lp_id);
    lp.initialize(
        &pair_id,
        &7u32,
        &String::from_str(env, "Coral LP"),
        &String::from_str(env, "CLP"),
    );
    let pair = PairClient::new(env, &pair_id);
    pair.initialize(&Address::generate(env), token_a, token_b, &lp_id);
    (pair, lp, pair_id)
}

impl<'a> World<'a> {
    /// `seed_new`: whether the destination pair already has liquidity (a
    /// subsequent mint) or is empty (the first mint, which locks the minimum).
    fn new(seed_new: bool) -> Self {
        let env = Env::default();
        // BLANKET MOCK (issue #314): this module is about ordering and state,
        // not authorization, and the migrator calls the pairs as a non-root
        // frame. The guards themselves are covered by `test::auth_matrix`.
        env.mock_all_auths_allowing_non_root_auth();

        let admin = Address::generate(&env);
        let t1 = env.register_stellar_asset_contract_v2(admin.clone()).address();
        let t2 = env.register_stellar_asset_contract_v2(admin).address();
        let (token_a, token_b) = if t1 < t2 { (t1, t2) } else { (t2, t1) };

        let (old, old_lp, old_id) = make_pair(&env, &token_a, &token_b);
        let (new, new_lp, new_id) = make_pair(&env, &token_a, &token_b);
        let migrator = MigratorClient::new(&env, &env.register(Migrator, ()));
        let user = Address::generate(&env);

        let mint = |token: &Address, to: &Address, amount: i128| {
            StellarAssetClient::new(&env, token).mint(to, &amount);
        };
        // Seed the old pair: the user is its LP.
        mint(&token_a, &old_id, 4 * SEED);
        mint(&token_b, &old_id, 4 * SEED);
        old.mint(&user);
        // A second LP, so the old pair is not a one-holder special case.
        let other_lp = Address::generate(&env);
        mint(&token_a, &old_id, SEED);
        mint(&token_b, &old_id, SEED);
        old.mint(&other_lp);

        if seed_new {
            let seeder = Address::generate(&env);
            mint(&token_a, &new_id, 3 * SEED);
            mint(&token_b, &new_id, 3 * SEED);
            new.mint(&seeder);
        }

        let user_lp = old_lp.balance(&user);
        assert!(user_lp > 0);
        World { env, token_a, token_b, old, new, old_lp, new_lp, migrator, user, user_lp }
    }

    fn bal(&self, token: &Address, who: &Address) -> i128 {
        TokenClient::new(&self.env, token).balance(who)
    }

    fn snapshot(&self) -> Snapshot {
        let (o, n) = (&self.old.address, &self.new.address);
        let (ra, rb, _) = self.old.get_reserves();
        let (na, nb, _) = self.new.get_reserves();
        Snapshot {
            user_old_lp: self.old_lp.balance(&self.user),
            user_new_lp: self.new_lp.balance(&self.user),
            user_a: self.bal(&self.token_a, &self.user),
            user_b: self.bal(&self.token_b, &self.user),
            old_reserves: (ra, rb),
            new_reserves: (na, nb),
            old_held: (self.bal(&self.token_a, o), self.bal(&self.token_b, o)),
            new_held: (self.bal(&self.token_a, n), self.bal(&self.token_b, n)),
            old_supply: self.old_lp.total_supply(),
            new_supply: self.new_lp.total_supply(),
            old_pending: self.old.pending_lp(&self.user),
        }
    }

    /// Total of `token` across the user and both pairs: must never change.
    fn total(&self, token: &Address) -> i128 {
        self.bal(token, &self.user)
            + self.bal(token, &self.old.address)
            + self.bal(token, &self.new.address)
    }

    fn migrate(&self, min_new_lp: i128) -> Result<i128, MigError> {
        match self.migrator.try_migrate(
            &self.user,
            &self.old.address,
            &self.new.address,
            &self.token_a,
            &self.token_b,
            &self.user_lp,
            &min_new_lp,
        ) {
            Ok(Ok(minted)) => Ok(minted),
            Err(Ok(e)) => Err(e),
            other => panic!("migrate failed outside the migrator: {:?}", other),
        }
    }
}

// ── Atomic migration ────────────────────────────────────────────────────────

#[test]
fn successful_migration_moves_the_position_and_conserves_value() {
    for seed_new in [false, true] {
        let w = World::new(seed_new);
        let (total_a, total_b) = (w.total(&w.token_a), w.total(&w.token_b));

        let minted = w.migrate(1).expect("migration must succeed");

        let after = w.snapshot();
        assert!(minted > 0);
        assert_eq!(after.user_old_lp, 0, "the old position is fully redeemed");
        assert_eq!(after.user_new_lp, minted, "the new position is what was minted");
        assert_eq!(after.old_pending, 0, "no staged LP is left behind");
        assert_eq!(w.total(&w.token_a), total_a, "token A is conserved (seed_new={seed_new})");
        assert_eq!(w.total(&w.token_b), total_b, "token B is conserved (seed_new={seed_new})");
        // The user keeps no dust outside the two positions.
        assert_eq!((after.user_a, after.user_b), (0, 0));
    }
}

#[test]
fn a_failure_at_any_step_rolls_back_everything() {
    for seed_new in [false, true] {
        for step in STEPS {
            let w = World::new(seed_new);
            let before = w.snapshot();
            w.migrator.set_fail_at(&step);

            assert_eq!(
                w.migrate(1),
                Err(MigError::Injected),
                "step {step} (seed_new={seed_new}) must fail the migration"
            );
            assert_eq!(
                w.snapshot(),
                before,
                "a failure after step {step} (seed_new={seed_new}) must leave no partial state"
            );

            // The reentrancy guards were released: the same migration now works.
            w.migrator.set_fail_at(&0);
            assert!(w.migrate(1).is_ok(), "retry after a failure at step {step}");
        }
    }
}

#[test]
fn a_slippage_floor_failure_after_mint_reverts_the_whole_migration() {
    for seed_new in [false, true] {
        let w = World::new(seed_new);
        let before = w.snapshot();
        assert_eq!(w.migrate(i128::MAX), Err(MigError::Slippage));
        assert_eq!(w.snapshot(), before, "VERIFY runs last, so it must undo MINT too");
    }
}

#[test]
fn a_pair_error_midway_also_rolls_back() {
    // Migrating more LP than the user holds fails inside STAGE.
    let w = World::new(true);
    let before = w.snapshot();
    let result = w.migrator.try_migrate(
        &w.user,
        &w.old.address,
        &w.new.address,
        &w.token_a,
        &w.token_b,
        &(w.user_lp + 1),
        &1,
    );
    assert!(result.is_err());
    assert_eq!(w.snapshot(), before);
}

// ── Why the sequence must not be split across transactions ──────────────────
//
// These tests run the same steps as separate transactions (as an off-chain
// script would) and show what an interruption leaves behind.

#[test]
fn interrupted_after_stage_the_lp_is_attributed_and_only_the_owner_can_burn_it() {
    let w = World::new(true);
    w.old.deposit_lp(&w.user, &w.user_lp);
    assert_eq!(w.old.pending_lp(&w.user), w.user_lp);

    // A third party cannot redeem it.
    let thief = Address::generate(&w.env);
    let thief_result = w.old.try_burn(&thief);
    assert!(
        thief_result.is_err() || matches!(thief_result, Ok(Ok((0, 0)))),
        "staged LP must not pay out to anyone else: {thief_result:?}"
    );
    assert_eq!(w.old.pending_lp(&w.user), w.user_lp, "the owner's stage is intact");

    // The owner can finish, or walk away by burning it back to tokens.
    let (a, b) = w.old.burn(&w.user);
    assert!(a > 0 && b > 0);
}

#[test]
fn interrupted_after_burn_the_value_sits_in_the_users_own_account() {
    let w = World::new(true);
    let (total_a, total_b) = (w.total(&w.token_a), w.total(&w.token_b));
    w.old.deposit_lp(&w.user, &w.user_lp);
    let (a, b) = w.old.burn(&w.user);

    // Nothing is stranded in a contract: the tokens are the user's.
    assert_eq!((w.bal(&w.token_a, &w.user), w.bal(&w.token_b, &w.user)), (a, b));
    assert_eq!(w.old.pending_lp(&w.user), 0);
    assert_eq!(w.total(&w.token_a), total_a);
    assert_eq!(w.total(&w.token_b), total_b);
}

#[test]
fn funding_the_new_pair_in_one_transaction_and_minting_in_another_hands_the_value_to_anyone() {
    let w = World::new(true);
    w.old.deposit_lp(&w.user, &w.user_lp);
    let (a, b) = w.old.burn(&w.user);
    // FUND commits here ...
    TokenClient::new(&w.env, &w.token_a).transfer(&w.user, &w.new.address, &a);
    TokenClient::new(&w.env, &w.token_b).transfer(&w.user, &w.new.address, &b);

    // ... and before the user's MINT lands, anyone can claim the deposit.
    let attacker = Address::generate(&w.env);
    let stolen = w.new.mint(&attacker);
    assert!(stolen > 0, "the first caller of mint is credited with the deposit");
    assert_eq!(w.new_lp.balance(&attacker), stolen);

    // The user's own mint now finds nothing to credit.
    let late = w.new.try_mint(&w.user);
    assert!(
        matches!(late, Err(_) | Ok(Err(_))) || w.new_lp.balance(&w.user) == 0,
        "the late minter must not also be credited: {late:?}"
    );
    assert_eq!(w.new_lp.balance(&w.user), 0, "the user lost the position");
}

#[test]
fn the_new_pair_rejects_a_mint_with_nothing_deposited() {
    // Guards the previous test: an empty mint is an error, not a silent zero, so
    // "the late minter got nothing" is not a vacuous pass.
    let w = World::new(true);
    let result = w.new.try_mint(&w.user);
    assert!(result.is_err(), "an empty mint must fail, got {result:?}");
}
