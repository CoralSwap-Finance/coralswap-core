//! Pair registry consistency (issue #323).
//!
//! `create_pair` writes the pair under both token orders (`Pair(token_0,
//! token_1)` and `Pair(token_1, token_0)`) and appends it once to `PairList`.
//! These tests lock in the resulting contract:
//!
//! - **Lookup is symmetric**: `get_pair(a, b) == get_pair(b, a)`, for every
//!   pair and whatever argument order it was created with, and it agrees with
//!   the deterministic `get_pair_address`.
//! - **Order is insertion order**: `get_all_pairs` lists each pair exactly once,
//!   in the order `create_pair` succeeded. It is not sorted by address or by
//!   argument order, and failed creations leave it untouched.
//! - **Pagination covers the list exactly once** for every page size, and an
//!   offset at the top of the `u32` range returns an empty page.
//!
//! Uses its own setup: the shared `setup_env` in `mod.rs` passes a
//! `fee_to_setter` that is not a signer, which `initialize` rejects.

use crate::{Factory, FactoryClient};
use soroban_sdk::{
    testutils::{Address as _, Events},
    xdr, Address, Bytes, Env, TryFromVal, Val, Vec,
};
use std::{fs, path::PathBuf, vec::Vec as StdVec};

fn load_wasm(file_name: &str) -> StdVec<u8> {
    let base = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target");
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

struct Registry<'a> {
    env: Env,
    factory: Address,
    client: FactoryClient<'a>,
    signers: Vec<Address>,
}

fn setup<'a>() -> Registry<'a> {
    let env = Env::default();
    // BLANKET MOCK (issue #314): registry bookkeeping, not authorization.
    // Guards are covered by the per-contract `auth_matrix` module.
    env.mock_all_auths();
    env.cost_estimate().budget().reset_unlimited();

    let factory = env.register(Factory, ());
    let client = FactoryClient::new(&env, &factory);
    let pair_hash = env
        .deployer()
        .upload_contract_wasm(Bytes::from_slice(&env, &load_wasm("coralswap_pair.wasm")));
    let lp_hash = env
        .deployer()
        .upload_contract_wasm(Bytes::from_slice(&env, &load_wasm("coralswap_lp_token.wasm")));
    let signers = Vec::from_array(
        &env,
        [Address::generate(&env), Address::generate(&env), Address::generate(&env)],
    );
    // `initialize` requires the fee_to_setter to be one of the signers.
    let fee_to_setter = signers.get(0).unwrap();
    client.initialize(&signers, &pair_hash, &pair_hash, &lp_hash, &fee_to_setter);
    Registry { env, factory, client, signers }
}

impl Registry<'_> {
    /// Two fresh tokens, returned in descending address order when `reversed`,
    /// so a test can create pairs with arguments that are not pre-sorted.
    fn tokens(&self, reversed: bool) -> (Address, Address) {
        let a = Address::generate(&self.env);
        let b = Address::generate(&self.env);
        let (lo, hi) = if a < b { (a, b) } else { (b, a) };
        if reversed {
            (hi, lo)
        } else {
            (lo, hi)
        }
    }

    fn all_pairs(&self) -> StdVec<Address> {
        let mut out = StdVec::new();
        let mut offset = 0;
        loop {
            let page = self.client.get_all_pairs(&offset, &50);
            if page.is_empty() {
                return out;
            }
            out.extend(page.iter());
            offset += page.len();
        }
    }

    /// `(pair, pair_index)` from the factory's `created` event in the last call.
    fn created_event(&self) -> (Address, u32) {
        let created = xdr::ScVal::Symbol(xdr::ScSymbol("created".try_into().unwrap()));
        let events = self.env.events().all().filter_by_contract(&self.factory);
        let data: StdVec<&xdr::ScVal> = events
            .events()
            .iter()
            .filter_map(|event| match &event.body {
                xdr::ContractEventBody::V0(body) if body.topics.first() == Some(&created) => {
                    Some(&body.data)
                }
                _ => None,
            })
            .collect();
        assert_eq!(data.len(), 1, "exactly one `created` event per create_pair");
        let data = Val::try_from_val(&self.env, data[0]).unwrap();
        <(Address, u32)>::try_from_val(&self.env, &data).unwrap()
    }
}

// ── Symmetric lookup ─────────────────────────────────────────────────────────

#[test]
fn lookup_is_symmetric_for_every_pair_and_either_creation_order() {
    let r = setup();
    for i in 0..6 {
        let (a, b) = r.tokens(i % 2 == 1);
        let pair = r.client.create_pair(&a, &b);

        assert_eq!(r.client.get_pair(&a, &b), Some(pair.clone()));
        assert_eq!(r.client.get_pair(&b, &a), Some(pair.clone()), "reverse order, pair {i}");
        assert_eq!(r.client.get_pair_address(&a, &b), pair);
        assert_eq!(r.client.get_pair_address(&b, &a), pair);
    }
}

#[test]
fn pairs_sharing_a_token_resolve_independently() {
    let r = setup();
    let [a, b, c, d] = [0; 4].map(|_| Address::generate(&r.env));
    let ab = r.client.create_pair(&a, &b);
    let ca = r.client.create_pair(&c, &a);
    let bc = r.client.create_pair(&b, &c);

    for (x, y, expected) in [(&a, &b, &ab), (&a, &c, &ca), (&b, &c, &bc)] {
        assert_eq!(r.client.get_pair(x, y).as_ref(), Some(expected));
        assert_eq!(r.client.get_pair(y, x).as_ref(), Some(expected));
    }
    assert_ne!(ab, ca);
    assert_ne!(ab, bc);
    assert_ne!(ca, bc);

    // Never created, in either order.
    assert_eq!(r.client.get_pair(&a, &d), None);
    assert_eq!(r.client.get_pair(&d, &a), None);
    assert_eq!(r.client.get_pair(&a, &a), None);
}

#[test]
fn a_rejected_creation_writes_neither_order() {
    let r = setup();
    let (a, b) = r.tokens(false);
    r.client.pause(&r.signers);
    assert!(r.client.try_create_pair(&b, &a).is_err());
    assert_eq!(r.client.get_pair(&a, &b), None);
    assert_eq!(r.client.get_pair(&b, &a), None);
    assert!(r.all_pairs().is_empty());
}

// ── Insertion order ──────────────────────────────────────────────────────────

#[test]
fn each_pair_is_listed_once_despite_two_index_writes() {
    let r = setup();
    let mut created = StdVec::new();
    for i in 0..7 {
        let (a, b) = r.tokens(i % 3 == 0);
        created.push(r.client.create_pair(&a, &b));
    }

    let listed = r.all_pairs();
    assert_eq!(listed.len(), created.len(), "one entry per pair, not per index key");
    assert_eq!(r.client.total_pairs(), created.len() as u32);
    assert_eq!(r.client.get_pair_count(), created.len() as u32);
    let mut unique = listed.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), listed.len(), "no duplicates");
    for pair in &listed {
        assert!(r.client.is_pair(pair));
    }
}

#[test]
fn get_all_pairs_is_insertion_order_not_address_or_argument_order() {
    let r = setup();
    let mut created = StdVec::new();
    // Mixed argument orders, and new pairs that reuse earlier tokens.
    let (a, b) = r.tokens(true);
    created.push(r.client.create_pair(&a, &b));
    let (c, d) = r.tokens(false);
    created.push(r.client.create_pair(&c, &d));
    created.push(r.client.create_pair(&d, &a));
    created.push(r.client.create_pair(&b, &c));
    let (e, f) = r.tokens(true);
    created.push(r.client.create_pair(&e, &f));

    assert_eq!(r.all_pairs(), created);
}

#[test]
fn created_event_index_matches_list_position() {
    let r = setup();
    for i in 0..5u32 {
        let (a, b) = r.tokens(i % 2 == 0);
        let pair = r.client.create_pair(&a, &b);
        assert_eq!(r.created_event(), (pair.clone(), i));
        assert_eq!(r.client.get_all_pairs(&i, &1).get(0), Some(pair));
    }
}

#[test]
fn failed_creations_leave_the_order_untouched() {
    let r = setup();
    let (a, b) = r.tokens(false);
    let first = r.client.create_pair(&a, &b);

    assert!(r.client.try_create_pair(&a, &b).is_err(), "duplicate");
    assert!(r.client.try_create_pair(&b, &a).is_err(), "duplicate, reversed");
    assert!(r.client.try_create_pair(&a, &a).is_err(), "identical tokens");
    r.client.pause(&r.signers);
    let (c, d) = r.tokens(true);
    assert!(r.client.try_create_pair(&c, &d).is_err(), "paused");
    assert_eq!(r.all_pairs(), [first.clone()]);
    assert_eq!(r.client.total_pairs(), 1);

    r.client.unpause(&r.signers);
    let second = r.client.create_pair(&c, &d);
    assert_eq!(r.all_pairs(), [first, second]);
    assert_eq!(r.client.get_pair(&a, &a), None);
}

// ── Pagination ───────────────────────────────────────────────────────────────

#[test]
fn every_page_size_covers_the_list_exactly_once_in_order() {
    let r = setup();
    let mut created = StdVec::new();
    for i in 0..7 {
        let (a, b) = r.tokens(i % 2 == 0);
        created.push(r.client.create_pair(&a, &b));
    }
    for limit in 1..=8u32 {
        let mut seen = StdVec::new();
        let mut offset = 0u32;
        loop {
            let page = r.client.get_all_pairs(&offset, &limit);
            assert!(page.len() <= limit);
            if page.is_empty() {
                break;
            }
            seen.extend(page.iter());
            offset += limit;
        }
        assert_eq!(seen, created, "limit {limit}");
    }
}

#[test]
fn offset_near_u32_max_returns_an_empty_page() {
    let r = setup();
    let (a, b) = r.tokens(false);
    r.client.create_pair(&a, &b);
    for offset in [u32::MAX, u32::MAX - 1, u32::MAX - 49] {
        assert!(r.client.get_all_pairs(&offset, &50).is_empty(), "offset {offset}");
    }
    assert!(r.client.get_all_pairs(&0, &0).is_empty(), "limit 0");
}
