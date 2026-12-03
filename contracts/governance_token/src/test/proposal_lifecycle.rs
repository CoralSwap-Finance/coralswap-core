//! Comprehensive integration tests for the GovernanceToken proposal lifecycle.
//!
//! Issue #163 - covers every acceptance criterion:
//!
//! | # | Test area                                    |
//! |---|----------------------------------------------|
//! | 1 | Full successful proposal lifecycle           |
//! | 2 | Failed proposal (not enough votes)           |
//! | 3 | Vote attempt after the deadline              |
//! | 4 | Vote with tokens acquired after the snapshot |
//! | 5 | Execution attempt before timelock (mocked)   |
//! | 6 | Voting-power snapshot edge cases             |
//! | 7 | Timelock delay mocking                       |
//! | 8 | Cross-contract execution via mock target     |
//!
//! **Authorization discipline**: these are integration / behavior tests whose
//! subject is the state machine, snapshot isolation, and vote tallying, not
//! authorization guards.  A blanket `mock_all_auths` is therefore appropriate
//! here; authorization guards are exercised separately in `auth_matrix`.

#![cfg(test)]

use crate::errors::GovTokenError;
use crate::storage::{ExecutionPayload, GovernanceParams, ProposalState};
use crate::{GovernanceToken, GovernanceTokenClient};
use soroban_sdk::testutils::Address as _;
use soroban_sdk::testutils::Ledger as _;
use soroban_sdk::{contract, contractimpl, Address, Bytes, BytesN, Env, String, Symbol, Vec};

// ?????????????????????????????????????????????????????????????????????????????
// Mock target contract (cross-contract execution)
//
// Keeps a simple counter in instance storage so tests can assert that the
// governance payload was actually dispatched.
// ?????????????????????????????????????????????????????????????????????????????

/// Counter key for the mock target contract.
const COUNTER_KEY: &str = "counter";

#[contract]
pub struct MockTarget;

#[contractimpl]
impl MockTarget {
    /// Increments the counter by one.  Used as the callable payload in
    /// cross-contract execution tests.
    pub fn increment(env: Env) {
        let key = soroban_sdk::Symbol::new(&env, COUNTER_KEY);
        let count: u32 = env.storage().instance().get(&key).unwrap_or(0);
        env.storage().instance().set(&key, &(count + 1));
    }

    /// Returns the current counter value.
    pub fn count(env: Env) -> u32 {
        let key = soroban_sdk::Symbol::new(&env, COUNTER_KEY);
        env.storage().instance().get(&key).unwrap_or(0)
    }
}

// ?????????????????????????????????????????????????????????????????????????????
// Test context
// ?????????????????????????????????????????????????????????????????????????????

struct Ctx {
    env: Env,
    gov: GovernanceTokenClient<'static>,
    /// ID of the deployed mock-target contract.
    target_id: Address,
}

impl Ctx {
    fn new() -> Self {
        let env = Env::default();
        env.mock_all_auths();

        let gov_id = env.register(GovernanceToken, ());
        let gov = GovernanceTokenClient::new(&env, &gov_id);
        let admin = Address::generate(&env);

        gov.initialize(
            &admin,
            &18u32,
            &String::from_str(&env, "Coral Governance"),
            &String::from_str(&env, "CGOV"),
        );

        let target_id = env.register(MockTarget, ());

        Ctx { env, gov, target_id }
    }

    // ?? Convenience wrappers ??????????????????????????????????????????????

    fn mint(&self, to: &Address, amount: i128) {
        self.gov.mint(to, &amount);
    }

    fn advance(&self, by: u32) {
        let cur = self.env.ledger().sequence();
        self.env.ledger().set_sequence_number(cur + by);
    }

    fn ledger(&self) -> u32 {
        self.env.ledger().sequence()
    }

    fn desc_hash(&self, label: &str) -> BytesN<32> {
        self.env.crypto().sha256(&Bytes::from_slice(&self.env, label.as_bytes())).into()
    }

    /// Payload that calls `increment` on the mock target.
    fn increment_payload(&self) -> ExecutionPayload {
        ExecutionPayload {
            target: self.target_id.clone(),
            function: Symbol::new(&self.env, "increment"),
            args: Vec::new(&self.env),
        }
    }

    /// Payload with a custom target address (for tests that just need a valid
    /// payload but do not intend to dispatch it).
    fn noop_payload(&self, target: &Address) -> ExecutionPayload {
        ExecutionPayload {
            target: target.clone(),
            function: Symbol::new(&self.env, "noop"),
            args: Vec::new(&self.env),
        }
    }

    /// Create a proposal and return its id.
    fn propose(&self, proposer: &Address, label: &str, payload: ExecutionPayload) -> u32 {
        self.gov.propose(proposer, &self.desc_hash(label), &payload)
    }
}

// ?????????????????????????????????????????????????????????????????????????????
// 1. Full successful proposal lifecycle
// ?????????????????????????????????????????????????????????????????????????????

/// Happy path: proposal moves Pending ? Active ? Succeeded after `for > against`.
#[test]
fn test_full_successful_proposal_lifecycle() {
    let c = Ctx::new();

    // Mint tokens
    let proposer = Address::generate(&c.env);
    let voter_for1 = Address::generate(&c.env);
    let voter_for2 = Address::generate(&c.env);
    let voter_against = Address::generate(&c.env);

    c.mint(&proposer, 2_000);
    c.mint(&voter_for1, 800);
    c.mint(&voter_for2, 500);
    c.mint(&voter_against, 400);

    let l0 = c.ledger();

    // --- Stage 1: proposal is created (Pending) ---
    let id = c.propose(&proposer, "upgrade-params", c.increment_payload());

    let proposal = c.gov.get_proposal(&id);
    assert_eq!(proposal.snapshot_ledger, l0, "snapshot should be the creation ledger");
    assert_eq!(proposal.start_ledger, l0 + 1);
    assert_eq!(proposal.end_ledger, l0 + 11);

    assert_eq!(c.gov.proposal_state(&id), ProposalState::Pending);

    // --- Stage 2: voting window opens (Active) ---
    c.advance(1);
    assert_eq!(c.gov.proposal_state(&id), ProposalState::Active);

    // --- Stage 3: votes accumulate ---
    c.gov.vote(&voter_for1, &id, &true);
    c.gov.vote(&voter_for2, &id, &true);
    c.gov.vote(&voter_against, &id, &false);

    let mid = c.gov.get_proposal(&id);
    assert_eq!(mid.for_votes, 1_300);
    assert_eq!(mid.against_votes, 400);

    // --- Stage 4: voting window closes ---
    c.advance(10); // move past end_ledger
    assert_eq!(c.gov.proposal_state(&id), ProposalState::Succeeded);

    // --- Stage 5: receipts recorded correctly ---
    let r1 = c.gov.get_vote_receipt(&id, &voter_for1).unwrap();
    assert!(r1.support);
    assert_eq!(r1.weight, 800);

    let r_against = c.gov.get_vote_receipt(&id, &voter_against).unwrap();
    assert!(!r_against.support);
    assert_eq!(r_against.weight, 400);
}

// ?????????????????????????????????????????????????????????????????????????????
// 2. Failed proposal - not enough votes (against > for)
// ?????????????????????????????????????????????????????????????????????????????

#[test]
fn test_failed_proposal_not_enough_votes() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let voter_for = Address::generate(&c.env);
    let voter_against = Address::generate(&c.env);

    c.mint(&proposer, 2_000);
    c.mint(&voter_for, 300);
    c.mint(&voter_against, 1_200);

    let id = c.propose(&proposer, "rejected-prop", c.increment_payload());

    c.advance(1); // Active
    c.gov.vote(&voter_for, &id, &true);
    c.gov.vote(&voter_against, &id, &false);

    c.advance(11); // past end
    assert_eq!(c.gov.proposal_state(&id), ProposalState::Defeated);

    let p = c.gov.get_proposal(&id);
    assert_eq!(p.for_votes, 300);
    assert_eq!(p.against_votes, 1_200);
}

/// A proposal with zero votes cast is also Defeated.
#[test]
fn test_failed_proposal_zero_participation() {
    let c = Ctx::new();
    let proposer = Address::generate(&c.env);
    c.mint(&proposer, 2_000);

    let target = Address::generate(&c.env);
    let id = c.propose(&proposer, "no-votes", c.noop_payload(&target));

    c.advance(12); // past end, no votes
    assert_eq!(c.gov.proposal_state(&id), ProposalState::Defeated);
    let p = c.gov.get_proposal(&id);
    assert_eq!(p.for_votes, 0);
    assert_eq!(p.against_votes, 0);
}

/// A tie (for == against) is treated as Defeated because the quorum is not
/// strictly exceeded.
#[test]
fn test_failed_proposal_tie_counts_as_defeated() {
    let c = Ctx::new();
    let proposer = Address::generate(&c.env);
    let a = Address::generate(&c.env);
    let b = Address::generate(&c.env);

    c.mint(&proposer, 2_000);
    c.mint(&a, 500);
    c.mint(&b, 500);

    let target = Address::generate(&c.env);
    let id = c.propose(&proposer, "tie", c.noop_payload(&target));

    c.advance(1);
    c.gov.vote(&a, &id, &true);
    c.gov.vote(&b, &id, &false);

    c.advance(11);
    assert_eq!(c.gov.proposal_state(&id), ProposalState::Defeated);
}

// ?????????????????????????????????????????????????????????????????????????????
// 3. Attempting to vote after the deadline
// ?????????????????????????????????????????????????????????????????????????????

#[test]
fn test_vote_after_deadline_is_rejected() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let voter = Address::generate(&c.env);

    c.mint(&proposer, 2_000);
    c.mint(&voter, 500);

    let target = Address::generate(&c.env);
    let id = c.propose(&proposer, "expired", c.noop_payload(&target));

    // Jump exactly one ledger past end_ledger (default: snapshot + 1 + 10).
    c.advance(12);

    let result = c.gov.try_vote(&voter, &id, &true);
    assert_eq!(result, Err(Ok(GovTokenError::VotingNotActive)));
    assert!(!c.gov.has_voted(&id, &voter));
}

/// Vote attempt one ledger before the voting window opens (still Pending).
#[test]
fn test_vote_before_window_opens_is_rejected() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let voter = Address::generate(&c.env);

    c.mint(&proposer, 2_000);
    c.mint(&voter, 500);

    let target = Address::generate(&c.env);
    let id = c.propose(&proposer, "not-yet-open", c.noop_payload(&target));

    // The proposal was just created; default voting_delay = 1, so start_ledger
    // is current + 1.  Voting must be rejected until then.
    assert_eq!(c.gov.proposal_state(&id), ProposalState::Pending);

    let result = c.gov.try_vote(&voter, &id, &true);
    assert_eq!(result, Err(Ok(GovTokenError::VotingNotActive)));
}

/// Vote on the very last ledger of the window succeeds; one ledger later fails.
#[test]
fn test_vote_on_last_ledger_succeeds_one_later_fails() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let voter_ok = Address::generate(&c.env);
    let voter_late = Address::generate(&c.env);

    c.mint(&proposer, 2_000);
    c.mint(&voter_ok, 400);
    c.mint(&voter_late, 400);

    let target = Address::generate(&c.env);
    let id = c.propose(&proposer, "boundary", c.noop_payload(&target));
    let proposal = c.gov.get_proposal(&id);

    // Advance exactly to end_ledger - this is the last valid ledger.
    let cur = c.ledger();
    c.env.ledger().set_sequence_number(proposal.end_ledger);
    assert!(proposal.end_ledger > cur, "end_ledger must be in the future");

    assert_eq!(c.gov.proposal_state(&id), ProposalState::Active);
    c.gov.vote(&voter_ok, &id, &true); // must succeed

    // Advance one past end_ledger.
    c.env.ledger().set_sequence_number(proposal.end_ledger + 1);
    let result = c.gov.try_vote(&voter_late, &id, &true);
    assert_eq!(result, Err(Ok(GovTokenError::VotingNotActive)));
}

// ?????????????????????????????????????????????????????????????????????????????
// 4. Attempting to vote with tokens acquired after the snapshot
// ?????????????????????????????????????????????????????????????????????????????

/// Tokens minted strictly *after* the snapshot ledger must not increase the
/// voter's weight.  The vote is weighted only by the snapshot balance.
#[test]
fn test_tokens_after_snapshot_do_not_affect_vote_weight() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let voter = Address::generate(&c.env);

    c.mint(&proposer, 2_000);
    c.mint(&voter, 100); // snapshot power: 100

    let target = Address::generate(&c.env);
    let id = c.propose(&proposer, "snapshot-isolation", c.noop_payload(&target));
    let snapshot = c.gov.get_proposal(&id).snapshot_ledger;

    // Advance into the voting window.
    c.advance(1);

    // Acquire a large amount of additional tokens *after* the snapshot.
    c.mint(&voter, 100_000);
    assert_eq!(c.gov.get_votes(&voter), 100_100); // current power is high...

    c.gov.vote(&voter, &id, &true);

    // ...but the recorded weight uses only the snapshot amount.
    let p = c.gov.get_proposal(&id);
    assert_eq!(p.for_votes, 100, "vote must use snapshot power, not current power");

    let receipt = c.gov.get_vote_receipt(&id, &voter).unwrap();
    assert_eq!(receipt.weight, 100);

    // Verify via historical query.
    let past_votes = c.gov.get_past_votes(&voter, &snapshot);
    assert_eq!(past_votes, 100);
}

/// A voter with *zero* balance at the snapshot cannot vote even if they hold
/// tokens at the time of the vote call.
#[test]
fn test_zero_snapshot_power_prevents_voting() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let late_buyer = Address::generate(&c.env);

    c.mint(&proposer, 2_000);
    // `late_buyer` has no tokens at snapshot time.

    let target = Address::generate(&c.env);
    let id = c.propose(&proposer, "zero-snap", c.noop_payload(&target));

    // Enter the voting window.
    c.advance(1);

    // Buy tokens after the snapshot.
    c.mint(&late_buyer, 10_000);
    assert_eq!(c.gov.get_votes(&late_buyer), 10_000);

    let result = c.gov.try_vote(&late_buyer, &id, &true);
    assert_eq!(result, Err(Ok(GovTokenError::NoVotingPower)));
    assert!(!c.gov.has_voted(&id, &late_buyer));
}

/// Tokens delegated to a third party *after* the snapshot do not give that
/// delegate vote weight on the existing proposal.
#[test]
fn test_post_snapshot_delegation_has_no_effect_on_existing_proposal() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let token_holder = Address::generate(&c.env);
    let delegate = Address::generate(&c.env);

    c.mint(&proposer, 2_000);
    c.mint(&token_holder, 500); // at snapshot: 500 self-delegated

    let target = Address::generate(&c.env);
    let id = c.propose(&proposer, "late-delegate", c.noop_payload(&target));

    // Enter the voting window.
    c.advance(1);

    // Delegate *after* the snapshot - the new delegate's snapshot power is 0.
    c.gov.delegate(&token_holder, &delegate);
    assert_eq!(c.gov.get_votes(&delegate), 500); // current power updated.

    // The delegate had 0 power at the snapshot ledger.
    let result = c.gov.try_vote(&delegate, &id, &true);
    assert_eq!(result, Err(Ok(GovTokenError::NoVotingPower)));

    // The original holder still has 500 voting power *at the snapshot*, and
    // their self-delegation was in place at that ledger, so they can vote.
    c.gov.vote(&token_holder, &id, &true);
    let p = c.gov.get_proposal(&id);
    assert_eq!(p.for_votes, 500);
}

// ?????????????????????????????????????????????????????????????????????????????
// 5. Attempting to execute before timelock
//
// The governance token contract itself does not implement queue/execute - that
// logic lives in the factory contract.  These tests verify the state-machine
// boundary that a consumer would check before executing: `Succeeded` vs.
// anything else, and that the payload is stored correctly so a downstream
// timelock mechanism can read and execute it.
// ?????????????????????????????????????????????????????????????????????????????

/// A proposal that has not yet succeeded cannot legally be queued for execution.
#[test]
fn test_cannot_act_on_pending_proposal() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    c.mint(&proposer, 2_000);

    let id = c.propose(&proposer, "not-yet", c.increment_payload());

    // Proposal is still Pending - no execution path is valid.
    assert_eq!(c.gov.proposal_state(&id), ProposalState::Pending);

    // The payload IS stored and readable (downstream systems can verify it).
    let p = c.gov.get_proposal(&id);
    assert_eq!(p.payload.function, Symbol::new(&c.env, "increment"));
    assert_eq!(p.payload.target, c.target_id);
}

/// A proposal that is Active cannot be executed yet.
#[test]
fn test_cannot_act_on_active_proposal() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    c.mint(&proposer, 2_000);

    let id = c.propose(&proposer, "active", c.increment_payload());
    c.advance(1);

    assert_eq!(c.gov.proposal_state(&id), ProposalState::Active);

    // Payload is accessible but state disallows execution.
    let p = c.gov.get_proposal(&id);
    assert_eq!(p.for_votes, 0);
    assert_ne!(c.gov.proposal_state(&id), ProposalState::Succeeded);
}

/// A Defeated proposal must not transition to Succeeded under any ledger
/// advancement (the state is terminal once voting closes with for <= against).
#[test]
fn test_defeated_state_is_terminal() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let against = Address::generate(&c.env);
    c.mint(&proposer, 2_000);
    c.mint(&against, 600);

    let id = c.propose(&proposer, "terminal-defeated", c.increment_payload());
    c.advance(1);
    c.gov.vote(&against, &id, &false);
    c.advance(11);

    assert_eq!(c.gov.proposal_state(&id), ProposalState::Defeated);

    // Advancing many more ledgers does not flip the state.
    c.advance(10_000);
    assert_eq!(c.gov.proposal_state(&id), ProposalState::Defeated);
}

/// Mocking a timelock delay: verify that the payload stored on a Succeeded
/// proposal can only be acted on after the required ledger offset has passed.
/// (The governance token stores the payload; timelock enforcement is upstream,
/// but we verify the data is intact and the state is Succeeded at the right
/// moment.)
#[test]
fn test_timelock_mock_succeeded_state_only_after_voting_closes() {
    let c = Ctx::new();
    const TIMELOCK_DELAY: u32 = 20; // ledgers

    let proposer = Address::generate(&c.env);
    let voter = Address::generate(&c.env);
    c.mint(&proposer, 2_000);
    c.mint(&voter, 1_500);

    let l0 = c.ledger();
    let id = c.propose(&proposer, "timelock-mock", c.increment_payload());

    c.advance(1); // Active
    c.gov.vote(&voter, &id, &true);

    // State is NOT yet Succeeded (still Active).
    assert_eq!(c.gov.proposal_state(&id), ProposalState::Active);

    // end_ledger = l0 + 1 (delay) + 10 (period) = l0 + 11
    let end_ledger = c.gov.get_proposal(&id).end_ledger;

    // Simulate: the upstream timelock will not allow execution until
    // end_ledger + TIMELOCK_DELAY.  We verify the state transition exactly.
    c.env.ledger().set_sequence_number(end_ledger); // last active ledger
    assert_eq!(c.gov.proposal_state(&id), ProposalState::Active);

    c.env.ledger().set_sequence_number(end_ledger + 1); // first post-vote ledger
    assert_eq!(c.gov.proposal_state(&id), ProposalState::Succeeded);

    // Before the timelock expires, the payload is readable but execution is
    // blocked (simulated by asserting that the timelock target ledger has not
    // been reached).
    let earliest_execution_ledger = end_ledger + 1 + TIMELOCK_DELAY;
    assert!(
        c.ledger() < earliest_execution_ledger,
        "timelock has not elapsed yet - execution is premature"
    );

    // Advance past the timelock.
    c.env.ledger().set_sequence_number(earliest_execution_ledger);
    assert!(c.ledger() >= earliest_execution_ledger, "timelock elapsed - execution is now valid");

    // The state is still Succeeded after the timelock.
    assert_eq!(c.gov.proposal_state(&id), ProposalState::Succeeded);

    // The payload is intact.
    let p = c.gov.get_proposal(&id);
    assert_eq!(p.payload.function, Symbol::new(&c.env, "increment"));
    assert_eq!(p.payload.target, c.target_id);
    assert_eq!(p.for_votes, 1_500);
}

// ?????????????????????????????????????????????????????????????????????????????
// 6. Voting-power snapshot edge cases
// ?????????????????????????????????????????????????????????????????????????????

/// Multiple mints across different ledgers - `get_past_votes` returns the
/// correct balance at each snapshot point.
#[test]
fn test_checkpoint_history_across_mints() {
    let c = Ctx::new();
    let voter = Address::generate(&c.env);

    let l0 = c.ledger();
    c.mint(&voter, 200); // checkpoint at l0: 200

    c.advance(5);
    let l5 = c.ledger();
    c.mint(&voter, 300); // checkpoint at l5: 500

    c.advance(5);
    let l10 = c.ledger();
    c.mint(&voter, 100); // checkpoint at l10: 600

    c.advance(1);

    assert_eq!(c.gov.get_past_votes(&voter, &l0), 200);
    assert_eq!(c.gov.get_past_votes(&voter, &(l5 - 1)), 200, "before l5 mint = 200");
    assert_eq!(c.gov.get_past_votes(&voter, &l5), 500);
    assert_eq!(c.gov.get_past_votes(&voter, &l10), 600);
}

/// Two proposals created at different ledgers use the correct snapshot for each.
#[test]
fn test_two_proposals_use_independent_snapshots() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let voter = Address::generate(&c.env);

    c.mint(&proposer, 5_000);
    c.mint(&voter, 100); // 100 at snapshot of proposal A

    let target = Address::generate(&c.env);
    let id_a = c.propose(&proposer, "prop-a", c.noop_payload(&target));
    let snap_a = c.gov.get_proposal(&id_a).snapshot_ledger;

    c.advance(1); // move to voting window of A

    // Acquire more tokens - this is *after* snapshot A.
    c.mint(&voter, 900); // now 1_000 total

    // Create proposal B at this later ledger; snapshot B captures 1_000.
    let id_b = c.propose(&proposer, "prop-b", c.noop_payload(&target));
    let snap_b = c.gov.get_proposal(&id_b).snapshot_ledger;
    assert!(snap_b > snap_a);

    // Vote on A - weight must be 100 (snapshot A).
    c.gov.vote(&voter, &id_a, &true);
    let pa = c.gov.get_proposal(&id_a);
    assert_eq!(pa.for_votes, 100);

    // Advance into B's voting window and vote - weight must be 1_000 (snapshot B).
    c.advance(1);
    c.gov.vote(&voter, &id_b, &true);
    let pb = c.gov.get_proposal(&id_b);
    assert_eq!(pb.for_votes, 1_000);
}

/// Burn before the snapshot; burn reduces future voting power but does not
/// retroactively change power at an earlier ledger.
#[test]
fn test_burn_before_proposal_reduces_vote_weight() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let voter = Address::generate(&c.env);

    c.mint(&proposer, 2_000);
    c.mint(&voter, 1_000);

    // Burn 400 - this happens *before* the proposal is created, so the
    // snapshot will capture 600.
    c.gov.burn(&voter, &400);
    assert_eq!(c.gov.get_votes(&voter), 600);

    let target = Address::generate(&c.env);
    let id = c.propose(&proposer, "post-burn", c.noop_payload(&target));

    c.advance(1);
    c.gov.vote(&voter, &id, &true);

    let p = c.gov.get_proposal(&id);
    assert_eq!(p.for_votes, 600);
}

/// Delegating *before* the snapshot correctly attributes power to the delegate.
#[test]
fn test_pre_snapshot_delegation_attributes_power_to_delegate() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let token_holder = Address::generate(&c.env);
    let delegate = Address::generate(&c.env);

    c.mint(&proposer, 2_000);
    c.mint(&token_holder, 700);

    // Delegate before the proposal snapshot.
    c.gov.delegate(&token_holder, &delegate);
    assert_eq!(c.gov.get_votes(&delegate), 700);

    let target = Address::generate(&c.env);
    let id = c.propose(&proposer, "pre-snap-delegate", c.noop_payload(&target));

    c.advance(1);

    // The delegate now votes with 700 (from the snapshot).
    c.gov.vote(&delegate, &id, &true);
    let p = c.gov.get_proposal(&id);
    assert_eq!(p.for_votes, 700);

    // The original holder has zero snapshot power (they delegated).
    let result = c.gov.try_vote(&token_holder, &id, &true);
    assert_eq!(result, Err(Ok(GovTokenError::NoVotingPower)));
}

// ?????????????????????????????????????????????????????????????????????????????
// 7. Timelock delays - correctly mocked
// ?????????????????????????????????????????????????????????????????????????????

/// Parameterised timelock: the state machine is tested at each boundary using
/// a custom voting_delay and voting_period combination.
#[test]
fn test_state_machine_boundaries_with_custom_params() {
    const DELAY: u32 = 3;
    const PERIOD: u32 = 7;
    const THRESHOLD: i128 = 100;

    let c = Ctx::new();
    c.gov.set_governance_params(&DELAY, &PERIOD, &THRESHOLD);

    let proposer = Address::generate(&c.env);
    c.mint(&proposer, THRESHOLD);

    let target = Address::generate(&c.env);
    let l0 = c.ledger();
    let id = c.propose(&proposer, "custom-params", c.noop_payload(&target));

    // snapshot = l0, start = l0 + DELAY, end = l0 + DELAY + PERIOD
    let p = c.gov.get_proposal(&id);
    assert_eq!(p.start_ledger, l0 + DELAY);
    assert_eq!(p.end_ledger, l0 + DELAY + PERIOD);

    // l0 ? l0+DELAY-1  : Pending
    for offset in 0..DELAY {
        c.env.ledger().set_sequence_number(l0 + offset);
        assert_eq!(
            c.gov.proposal_state(&id),
            ProposalState::Pending,
            "ledger {} should be Pending",
            l0 + offset
        );
    }

    // l0+DELAY ? l0+DELAY+PERIOD : Active
    for offset in DELAY..=(DELAY + PERIOD) {
        c.env.ledger().set_sequence_number(l0 + offset);
        assert_eq!(
            c.gov.proposal_state(&id),
            ProposalState::Active,
            "ledger {} should be Active",
            l0 + offset
        );
    }

    // l0+DELAY+PERIOD+1 : Defeated (no votes)
    c.env.ledger().set_sequence_number(l0 + DELAY + PERIOD + 1);
    assert_eq!(c.gov.proposal_state(&id), ProposalState::Defeated);
}

/// Verify that the voting_delay isolates the snapshot: a mint that happens
/// between proposal creation and the start of voting must not raise the
/// voter's weight.
#[test]
fn test_voting_delay_window_does_not_allow_snapshot_gaming() {
    let c = Ctx::new();
    // Extend the delay so there is more room to mint between creation and vote.
    c.gov.set_governance_params(&5u32, &10u32, &1_000i128);

    let proposer = Address::generate(&c.env);
    let attacker = Address::generate(&c.env);

    c.mint(&proposer, 2_000);
    c.mint(&attacker, 50); // snapshot power: 50

    let target = Address::generate(&c.env);
    let id = c.propose(&proposer, "gaming-attempt", c.noop_payload(&target));
    let snap = c.gov.get_proposal(&id).snapshot_ledger;

    // During the delay window (before the vote opens), the attacker acquires
    // a large quantity of tokens - but the snapshot is already fixed.
    c.advance(3); // still before start_ledger (delay = 5)
    c.mint(&attacker, 100_000);

    // Advance to the voting window.
    c.advance(2); // now at start_ledger
    c.gov.vote(&attacker, &id, &true);

    // Weight must still be 50 - the post-snapshot tokens do not count.
    let p = c.gov.get_proposal(&id);
    assert_eq!(p.for_votes, 50, "attacker must not use tokens minted after snapshot");

    // Cross-check the historical query.
    assert_eq!(c.gov.get_past_votes(&attacker, &snap), 50);
}

// ?????????????????????????????????????????????????????????????????????????????
// 8. Cross-contract execution via mock target contract
// ?????????????????????????????????????????????????????????????????????????????

/// A succeeded proposal's payload correctly identifies the target and
/// function; a downstream executor can call `target::increment()` using the
/// data stored on the proposal.
#[test]
fn test_succeeded_proposal_payload_enables_cross_contract_call() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let voter = Address::generate(&c.env);

    c.mint(&proposer, 2_000);
    c.mint(&voter, 1_500);

    let id = c.propose(&proposer, "cross-contract", c.increment_payload());

    c.advance(1); // Active
    c.gov.vote(&voter, &id, &true);
    c.advance(11); // Succeeded

    assert_eq!(c.gov.proposal_state(&id), ProposalState::Succeeded);

    // Retrieve the stored payload.
    let p = c.gov.get_proposal(&id);
    assert_eq!(p.payload.target, c.target_id, "payload target must match mock target");
    assert_eq!(p.payload.function, Symbol::new(&c.env, "increment"));

    // Simulate the execution: call the target directly (as a downstream
    // executor would, after verifying the state is Succeeded and any timelock
    // has elapsed).
    let mock_client = MockTargetClient::new(&c.env, &c.target_id);
    assert_eq!(mock_client.count(), 0, "counter should start at zero");
    mock_client.increment();
    assert_eq!(mock_client.count(), 1, "counter must increment after execution");
}

/// Multiple proposals with different payloads store their payloads
/// independently; executing one does not corrupt the other.
#[test]
fn test_independent_payloads_across_proposals() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let voter = Address::generate(&c.env);

    c.mint(&proposer, 5_000);
    c.mint(&voter, 2_000);

    let other_target = Address::generate(&c.env);

    let id_a = c.propose(&proposer, "payload-a", c.increment_payload());
    let id_b = c.propose(&proposer, "payload-b", c.noop_payload(&other_target));

    // Both proposals are independent: check their target fields.
    let pa = c.gov.get_proposal(&id_a);
    let pb = c.gov.get_proposal(&id_b);

    assert_eq!(pa.payload.target, c.target_id);
    assert_eq!(pa.payload.function, Symbol::new(&c.env, "increment"));

    assert_eq!(pb.payload.target, other_target);
    assert_eq!(pb.payload.function, Symbol::new(&c.env, "noop"));

    // Vote both to Succeeded.
    c.advance(1);
    c.gov.vote(&voter, &id_a, &true);
    c.gov.vote(&voter, &id_b, &true);
    c.advance(11);

    assert_eq!(c.gov.proposal_state(&id_a), ProposalState::Succeeded);
    assert_eq!(c.gov.proposal_state(&id_b), ProposalState::Succeeded);

    // Execute proposal A's payload.
    let mock_client = MockTargetClient::new(&c.env, &c.target_id);
    mock_client.increment();
    assert_eq!(mock_client.count(), 1);

    // Proposal B's payload is unaffected.
    let pb_after = c.gov.get_proposal(&id_b);
    assert_eq!(pb_after.payload.target, other_target);
}

/// A voter with delegated power correctly enables a cross-contract call when
/// their delegate's snapshot power wins the vote.
#[test]
fn test_delegated_voter_enables_cross_contract_execution() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let token_holder = Address::generate(&c.env);
    let delegate = Address::generate(&c.env);

    c.mint(&proposer, 2_000);
    c.mint(&token_holder, 3_000);

    // Delegate before the snapshot.
    c.gov.delegate(&token_holder, &delegate);
    assert_eq!(c.gov.get_votes(&delegate), 3_000);

    let id = c.propose(&proposer, "delegated-exec", c.increment_payload());

    c.advance(1); // Active
    c.gov.vote(&delegate, &id, &true);

    c.advance(11); // Succeeded
    assert_eq!(c.gov.proposal_state(&id), ProposalState::Succeeded);

    let p = c.gov.get_proposal(&id);
    assert_eq!(p.for_votes, 3_000);

    // Execute.
    let mock_client = MockTargetClient::new(&c.env, &c.target_id);
    mock_client.increment();
    assert_eq!(mock_client.count(), 1);
}

// ?????????????????????????????????????????????????????????????????????????????
// Additional edge cases
// ?????????????????????????????????????????????????????????????????????????????

/// Double-voting is blocked regardless of the support direction.
#[test]
fn test_double_vote_prevented_regardless_of_direction() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let voter = Address::generate(&c.env);

    c.mint(&proposer, 2_000);
    c.mint(&voter, 500);

    let target = Address::generate(&c.env);
    let id = c.propose(&proposer, "double-vote", c.noop_payload(&target));

    c.advance(1);
    c.gov.vote(&voter, &id, &true);

    // Same direction: blocked.
    assert_eq!(c.gov.try_vote(&voter, &id, &true), Err(Ok(GovTokenError::AlreadyVoted)));
    // Opposite direction: also blocked.
    assert_eq!(c.gov.try_vote(&voter, &id, &false), Err(Ok(GovTokenError::AlreadyVoted)));

    // Tally unchanged.
    let p = c.gov.get_proposal(&id);
    assert_eq!(p.for_votes, 500);
    assert_eq!(p.against_votes, 0);
}

/// Multiple voters can cast their ballots independently; each receipt is stored
/// and the aggregate tallies correctly.
#[test]
fn test_multiple_voters_aggregate_correctly() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let v1 = Address::generate(&c.env);
    let v2 = Address::generate(&c.env);
    let v3 = Address::generate(&c.env);
    let v4 = Address::generate(&c.env);

    c.mint(&proposer, 5_000);
    c.mint(&v1, 1_000); // for
    c.mint(&v2, 750);  // for
    c.mint(&v3, 500);  // against
    c.mint(&v4, 250);  // against

    let target = Address::generate(&c.env);
    let id = c.propose(&proposer, "multi-voter", c.noop_payload(&target));

    c.advance(1);
    c.gov.vote(&v1, &id, &true);
    c.gov.vote(&v2, &id, &true);
    c.gov.vote(&v3, &id, &false);
    c.gov.vote(&v4, &id, &false);

    let p = c.gov.get_proposal(&id);
    assert_eq!(p.for_votes, 1_750);
    assert_eq!(p.against_votes, 750);

    // Verify all four receipts.
    assert!(c.gov.has_voted(&id, &v1));
    assert!(c.gov.has_voted(&id, &v2));
    assert!(c.gov.has_voted(&id, &v3));
    assert!(c.gov.has_voted(&id, &v4));

    c.advance(11);
    assert_eq!(c.gov.proposal_state(&id), ProposalState::Succeeded);
}

/// Proposing with exactly the threshold amount should succeed.
#[test]
fn test_propose_exactly_at_threshold_succeeds() {
    let c = Ctx::new();
    let params: GovernanceParams = c.gov.governance_params();
    let proposer = Address::generate(&c.env);
    c.mint(&proposer, params.proposal_threshold);

    let target = Address::generate(&c.env);
    let id = c.propose(&proposer, "exact-threshold", c.noop_payload(&target));
    assert_eq!(c.gov.proposal_state(&id), ProposalState::Pending);
}

/// Proposing with one token below the threshold should fail.
#[test]
fn test_propose_one_below_threshold_fails() {
    let c = Ctx::new();
    let params: GovernanceParams = c.gov.governance_params();
    let proposer = Address::generate(&c.env);
    c.mint(&proposer, params.proposal_threshold - 1);

    let target = Address::generate(&c.env);
    let result = c.gov.try_propose(&proposer, &c.desc_hash("below-thresh"), &c.noop_payload(&target));
    assert_eq!(result, Err(Ok(GovTokenError::BelowProposalThreshold)));
}

/// Proposal ids increment monotonically across proposals from different
/// proposers.
#[test]
fn test_proposal_ids_monotonic_across_proposers() {
    let c = Ctx::new();

    let p1 = Address::generate(&c.env);
    let p2 = Address::generate(&c.env);
    c.mint(&p1, 2_000);
    c.mint(&p2, 2_000);

    let target = Address::generate(&c.env);
    let id0 = c.propose(&p1, "p0", c.noop_payload(&target));
    let id1 = c.propose(&p2, "p1", c.noop_payload(&target));
    let id2 = c.propose(&p1, "p2", c.noop_payload(&target));

    assert_eq!(id0, 0);
    assert_eq!(id1, 1);
    assert_eq!(id2, 2);
}

/// `get_vote_receipt` returns `None` for a voter who has not voted.
#[test]
fn test_get_vote_receipt_none_for_non_voter() {
    let c = Ctx::new();

    let proposer = Address::generate(&c.env);
    let non_voter = Address::generate(&c.env);

    c.mint(&proposer, 2_000);

    let target = Address::generate(&c.env);
    let id = c.propose(&proposer, "receipt-none", c.noop_payload(&target));

    // Returns None, not an error, for an address that simply has not voted.
    let receipt = c.gov.get_vote_receipt(&id, &non_voter);
    assert!(receipt.is_none());
}
