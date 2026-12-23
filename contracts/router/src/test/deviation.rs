//! `max_deviation_bps` on `Router::add_liquidity` / `remove_liquidity`
//! (issue #328).
//!
//! The caller's amounts were computed from a quote, which fixes a price
//! (`b / a`). The optional guard compares it with the pool's price read at
//! execution and reverts with `ReserveDeviationExceeded` when they differ by
//! more than the tolerance, in basis points of the quoted price. `None` keeps
//! the old behaviour.
//!
//! The pool is seeded 1_000_000_000 : 2_000_000_000, so its price is exactly
//! 2.0. Quoting at 2.2 is a deviation of 0.2 / 2.2 = 909.09 bps, which makes
//! 909 the largest tolerance that must still revert and 910 the smallest that
//! must pass.


use super::add_liquidity_boundary::{setup_pool, Pool};
use crate::errors::RouterError;
use soroban_sdk::InvokeError;
use crate::helpers::check_reserve_deviation;

const RESERVE_A: i128 = 1_000_000_000;
const RESERVE_B: i128 = 2_000_000_000;

fn pool<'a>() -> Pool<'a> {
    setup_pool(RESERVE_A, RESERVE_B)
}

/// Flattens a client result into `Result<T, RouterError>`. The test client
/// reports contract errors as host `Error` values, so they are converted back.
fn flat<T, E: core::fmt::Debug>(
    r: Result<Result<T, E>, Result<soroban_sdk::Error, InvokeError>>,
) -> Result<T, RouterError> {
    match r {
        Ok(Ok(v)) => Ok(v),
        Err(Ok(e)) => Err(RouterError::try_from(e).expect("a router error")),
        other => panic!("unexpected outcome: {:?}", other.map(|_| ())),
    }
}

/// `add_liquidity` quoted at `desired`, with permissive minimums so only the
/// deviation guard can fail.
fn add(
    pool: &Pool,
    desired: (i128, i128),
    max_dev: Option<u32>,
) -> Result<(i128, i128, i128), RouterError> {
    flat(pool.router.try_add_liquidity(
        &pool.token_a,
        &pool.token_b,
        &desired.0,
        &desired.1,
        &1,
        &1,
        &pool.user,
        &u64::MAX,
        &None,
        &max_dev,
    ))
}

fn remove(
    pool: &Pool,
    liquidity: i128,
    mins: (i128, i128),
    max_dev: Option<u32>,
) -> Result<(i128, i128), RouterError> {
    flat(pool.router.try_remove_liquidity(
        &pool.token_a,
        &pool.token_b,
        &liquidity,
        &mins.0,
        &mins.1,
        &pool.user,
        &u64::MAX,
        &None,
        &max_dev,
    ))
}

// ── add_liquidity ───────────────────────────────────────────────────────────

#[test]
fn add_without_a_limit_is_unchanged_even_for_a_very_stale_quote() {
    let p = pool();
    // Quoted at 10x the pool price: no limit, so it executes as before.
    assert!(add(&p, (1_000_000, 10_000_000), None).is_ok());
}

#[test]
fn add_at_the_quoted_price_passes_even_with_a_zero_tolerance() {
    let p = pool();
    assert!(add(&p, (1_000_000, 2_000_000), Some(0)).is_ok());
}

#[test]
fn add_reverts_when_the_pool_price_is_below_the_quote_beyond_tolerance() {
    let p = pool();
    let lp_before = p.lp.balance(&p.user);
    // Quote 2.2 vs pool 2.0 -> 909.09 bps.
    assert_eq!(
        add(&p, (1_000_000, 2_200_000), Some(909)),
        Err(RouterError::ReserveDeviationExceeded)
    );
    assert_eq!(p.lp.balance(&p.user), lp_before, "a reverted call mints nothing");
    let (ra, rb, _) = p.pair.get_reserves();
    assert_eq!((ra, rb), (RESERVE_A, RESERVE_B), "a reverted call moves no reserves");
}

#[test]
fn add_passes_at_the_exact_tolerance_boundary() {
    let p = pool();
    assert!(add(&p, (1_000_000, 2_200_000), Some(910)).is_ok());
}

#[test]
fn add_reverts_when_the_pool_price_is_above_the_quote_beyond_tolerance() {
    let p = pool();
    // Quote 1.8 vs pool 2.0 -> 0.2 / 1.8 = 1111.1 bps.
    assert_eq!(
        add(&p, (1_000_000, 1_800_000), Some(1_111)),
        Err(RouterError::ReserveDeviationExceeded)
    );
    assert!(add(&p, (1_000_000, 1_800_000), Some(1_112)).is_ok());
}

#[test]
fn add_applies_the_same_guard_when_the_tokens_are_passed_in_reverse_order() {
    let p = pool();
    let (a, b) = (p.token_b.clone(), p.token_a.clone());
    // Same 2.2 quote, expressed with the tokens swapped (token_b first).
    let call = |max_dev: u32| {
        flat(p.router.try_add_liquidity(
            &a,
            &b,
            &2_200_000,
            &1_000_000,
            &1_800_000,
            &900_000,
            &p.user,
            &u64::MAX,
            &None,
            &Some(max_dev),
        ))
    };
    assert_eq!(call(909), Err(RouterError::ReserveDeviationExceeded));
    assert!(call(910).is_ok());
}

#[test]
fn a_tolerance_above_100_percent_is_rejected() {
    let p = pool();
    assert_eq!(
        add(&p, (1_000_000, 2_000_000), Some(10_001)),
        Err(RouterError::InvalidDeviationBps)
    );
    assert!(add(&p, (1_000_000, 2_000_000), Some(10_000)).is_ok());
}

// ── remove_liquidity ────────────────────────────────────────────────────────

/// Gives the user LP tokens to withdraw and returns how many.
fn deposit(p: &Pool) -> i128 {
    add(p, (10_000_000, 20_000_000), None).expect("seed deposit").2
}

#[test]
fn remove_without_a_limit_is_unchanged() {
    let p = pool();
    let lp = deposit(&p);
    // Zero minimums and no limit: the pre-existing behaviour.
    assert!(remove(&p, lp / 2, (0, 0), None).is_ok());
}

#[test]
fn remove_reverts_on_a_stale_quote_and_moves_nothing() {
    let p = pool();
    let lp = deposit(&p);
    let lp_before = p.lp.balance(&p.user);
    let reserves_before = p.pair.get_reserves();

    // Minimums quoted at price 2.2; pool is at 2.0 -> 909 bps.
    assert_eq!(
        remove(&p, lp / 2, (1_000, 2_200), Some(909)),
        Err(RouterError::ReserveDeviationExceeded)
    );
    assert_eq!(p.lp.balance(&p.user), lp_before, "the LP must not move on a revert");
    assert_eq!(p.pair.get_reserves(), reserves_before);
}

#[test]
fn remove_passes_within_tolerance() {
    let p = pool();
    let lp = deposit(&p);
    assert!(remove(&p, lp / 2, (1_000, 2_200), Some(910)).is_ok());
}

#[test]
fn remove_at_the_quoted_price_passes_with_zero_tolerance() {
    let p = pool();
    let lp = deposit(&p);
    assert!(remove(&p, lp / 2, (1_000, 2_000), Some(0)).is_ok());
}

#[test]
fn remove_with_a_limit_needs_positive_minimums() {
    let p = pool();
    let lp = deposit(&p);
    // A zero minimum has no price to compare with.
    assert_eq!(remove(&p, lp / 2, (0, 2_000), Some(500)), Err(RouterError::ZeroAmount));
    assert_eq!(remove(&p, lp / 2, (1_000, 0), Some(500)), Err(RouterError::ZeroAmount));
}

#[test]
fn remove_rejects_a_tolerance_above_100_percent() {
    let p = pool();
    let lp = deposit(&p);
    assert_eq!(
        remove(&p, lp / 2, (1_000, 2_000), Some(10_001)),
        Err(RouterError::InvalidDeviationBps)
    );
}

// ── the pure check ──────────────────────────────────────────────────────────

#[test]
fn check_is_a_noop_without_a_limit() {
    assert_eq!(check_reserve_deviation(1, 1_000_000, 1_000_000, 1, None), Ok(()));
    assert_eq!(check_reserve_deviation(0, 0, 0, 0, None), Ok(()));
}

#[test]
fn check_skips_an_empty_pool_because_it_has_no_price() {
    assert_eq!(check_reserve_deviation(0, 0, 1_000, 5_000, Some(0)), Ok(()));
    assert_eq!(check_reserve_deviation(0, 7, 1_000, 5_000, Some(0)), Ok(()));
    assert_eq!(check_reserve_deviation(7, 0, 1_000, 5_000, Some(0)), Ok(()));
}

#[test]
fn check_is_exact_at_the_boundary() {
    // Pool 1 : 2, quote 1 : 2.2 -> deviation 0.2 / 2.2 = 909.09 bps.
    let c = |bps| check_reserve_deviation(1_000_000, 2_000_000, 1_000_000, 2_200_000, Some(bps));
    assert_eq!(c(909), Err(RouterError::ReserveDeviationExceeded));
    assert_eq!(c(910), Ok(()));
    // An exact tie is allowed: pool 1 : 2, quote 1 : 4 is exactly 5_000 bps.
    let t = |bps| check_reserve_deviation(1, 2, 1, 4, Some(bps));
    assert_eq!(t(4_999), Err(RouterError::ReserveDeviationExceeded));
    assert_eq!(t(5_000), Ok(()));
}

#[test]
fn check_does_not_overflow_at_extreme_magnitudes() {
    let big = i128::MAX / 4;
    // Identical prices at ~2^125: zero deviation, must not wrap or panic.
    assert_eq!(check_reserve_deviation(big, big, big, big, Some(0)), Ok(()));
    // A 2x price gap at the same scale still reverts.
    assert_eq!(
        check_reserve_deviation(big, big, big, big / 2, Some(100)),
        Err(RouterError::ReserveDeviationExceeded)
    );
}

#[test]
fn check_rejects_a_zero_sided_quote_when_a_limit_is_set() {
    assert_eq!(check_reserve_deviation(5, 5, 0, 5, Some(100)), Err(RouterError::ZeroAmount));
    assert_eq!(check_reserve_deviation(5, 5, 5, 0, Some(100)), Err(RouterError::ZeroAmount));
}

