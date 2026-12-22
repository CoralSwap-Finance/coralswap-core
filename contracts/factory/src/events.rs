use soroban_sdk::{
    contractevent, contracttype, Address, BytesN, Env, Symbol, Val, Vec,
};

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AuthorityKind {
    Setter,
    Multisig,
}

#[contractevent]
#[derive(Clone)]
pub struct Initialized {
    pub signers: Vec<Address>,
    pub pair_wasm_hash: BytesN<32>,
    pub concentrated_pair_wasm_hash: BytesN<32>,
    pub lp_token_wasm_hash: BytesN<32>,
    pub fee_to_setter: Address,
}

#[contractevent]
#[derive(Clone)]
pub struct PairCreated {
    #[topic]
    pub token_a: Address,
    #[topic]
    pub token_b: Address,
    pub pair: Address,
    pub pair_index: u32,
}

#[contractevent]
#[derive(Clone)]
pub struct Paused {
    pub authority_kind: AuthorityKind,
    pub signers: Vec<Address>,
}

#[contractevent]
#[derive(Clone)]
pub struct Unpaused {
    pub authority_kind: AuthorityKind,
    pub signers: Vec<Address>,
}

#[contractevent]
#[derive(Clone)]
pub struct Sync {
    pub paused: bool,
    pub pair_count: u32,
}

#[contractevent]
#[derive(Clone)]
pub struct PairFrozenEvent {
    #[topic]
    pub pair: Address,
    pub authority_kind: AuthorityKind,
    pub signers: Vec<Address>,
    pub ledger: u32,
}

#[contractevent]
#[derive(Clone)]
pub struct PairUnfrozenEvent {
    #[topic]
    pub pair: Address,
    pub authority_kind: AuthorityKind,
    pub signers: Vec<Address>,
    pub ledger: u32,
}

#[contractevent]
#[derive(Clone)]
pub struct FeeToSet {
    pub fee_to: Option<Address>,
}

#[contractevent]
#[derive(Clone)]
pub struct ProtocolFeeUpdated {
    pub old_fee_to: Option<Address>,
    pub new_fee_to: Option<Address>,
    pub old_fee_bps: u32,
    pub new_fee_bps: u32,
}

#[contractevent]
#[derive(Clone)]
pub struct FeeToSetterChanged {
    pub old_setter: Address,
    pub new_setter: Address,
}

#[contractevent]
#[derive(Clone)]
pub struct PairFeeOverrideSet {
    #[topic]
    pub pair: Address,
    pub old_fee_bps: u32,
    pub new_fee_bps: u32,
    pub ledger: u32,
}

#[contractevent]
#[derive(Clone)]
pub struct PairLpTokenPauseChanged {
    #[topic]
    pub pair: Address,
    pub setter: Address,
    pub paused: bool,
}

#[contractevent]
#[derive(Clone)]
pub struct PairStaleThresholdChanged {
    #[topic]
    pub pair: Address,
    pub setter: Address,
    pub threshold: u32,
}

#[contractevent]
#[derive(Clone)]
pub struct ProtocolFeeCollected {
    #[topic]
    pub token: Address,
    pub amount: i128,
}

#[contractevent]
#[derive(Clone)]
pub struct UpgradeProposed {
    #[topic]
    pub new_wasm_hash: BytesN<32>,
}

#[contractevent]
#[derive(Clone)]
pub struct UpgradeExecuted {
    pub new_version: u32,
}

#[contractevent]
#[derive(Clone)]
pub struct UpgradeCancelled {
    #[topic]
    pub wasm_hash: BytesN<32>,
}

#[contractevent]
#[derive(Clone)]
pub struct ProposalCreated {
    pub id: u32,
    pub target: Address,
    pub function: Symbol,
    pub args: Vec<Val>,
    pub proposed_at_ledger: u32,
}

#[contractevent]
#[derive(Clone)]
pub struct ProposalQueued {
    pub id: u32,
    pub target: Address,
    pub queued_at_ledger: u32,
}

#[contractevent]
#[derive(Clone)]
pub struct ProposalExecuted {
    pub id: u32,
    pub target: Address,
    pub ledger: u32,
}

#[allow(dead_code)]
pub struct FactoryEvents;

impl FactoryEvents {
    pub fn initialized(
        env: &Env,
        signers: &Vec<Address>,
        pair_wasm_hash: &BytesN<32>,
        concentrated_pair_wasm_hash: &BytesN<32>,
        lp_token_wasm_hash: &BytesN<32>,
        fee_to_setter: &Address,
    ) {
        Initialized {
            signers: signers.clone(),
            pair_wasm_hash: pair_wasm_hash.clone(),
            concentrated_pair_wasm_hash: concentrated_pair_wasm_hash.clone(),
            lp_token_wasm_hash: lp_token_wasm_hash.clone(),
            fee_to_setter: fee_to_setter.clone(),
        }
        .publish(env);
    }

    pub fn pair_created(
        env: &Env,
        token_a: &Address,
        token_b: &Address,
        pair: &Address,
        pair_index: u32,
    ) {
        PairCreated {
            token_a: token_a.clone(),
            token_b: token_b.clone(),
            pair: pair.clone(),
            pair_index,
        }
        .publish(env);
    }

    pub fn paused(env: &Env, signers: &Vec<Address>) {
        Paused { authority_kind: AuthorityKind::Multisig, signers: signers.clone() }.publish(env);
    }

    pub fn unpaused(env: &Env, signers: &Vec<Address>) {
        Unpaused { authority_kind: AuthorityKind::Multisig, signers: signers.clone() }.publish(env);
    }

    pub fn sync(env: &Env, paused: bool, pair_count: u32) {
        Sync { paused, pair_count }.publish(env);
    }

    pub fn pair_frozen(
        env: &Env,
        pair: &Address,
        authority_kind: AuthorityKind,
        signers: &Vec<Address>,
        ledger: u32,
    ) {
        PairFrozenEvent {
            pair: pair.clone(),
            authority_kind,
            signers: signers.clone(),
            ledger,
        }
        .publish(env);
    }

    pub fn pair_unfrozen(env: &Env, pair: &Address, signers: &Vec<Address>, ledger: u32) {
        PairUnfrozenEvent {
            pair: pair.clone(),
            authority_kind: AuthorityKind::Multisig,
            signers: signers.clone(),
            ledger,
        }
        .publish(env);
    }

    pub fn upgrade_proposed(env: &Env, new_wasm_hash: &BytesN<32>) {
        UpgradeProposed { new_wasm_hash: new_wasm_hash.clone() }.publish(env);
    }

    pub fn upgrade_executed(env: &Env, new_version: u32) {
        UpgradeExecuted { new_version }.publish(env);
    }

    pub fn upgrade_cancelled(env: &Env, wasm_hash: &BytesN<32>) {
        UpgradeCancelled { wasm_hash: wasm_hash.clone() }.publish(env);
    }

    pub fn fee_to_set(env: &Env, fee_to: &Option<Address>) {
        FeeToSet { fee_to: fee_to.clone() }.publish(env);
    }

    pub fn fee_to_setter_changed(env: &Env, old_setter: &Address, new_setter: &Address) {
        FeeToSetterChanged {
            old_setter: old_setter.clone(),
            new_setter: new_setter.clone(),
        }
        .publish(env);
    }

    pub fn protocol_fee_updated(
        env: &Env,
        old_fee_to: &Option<Address>,
        new_fee_to: &Option<Address>,
        old_fee_bps: u32,
        new_fee_bps: u32,
    ) {
        ProtocolFeeUpdated {
            old_fee_to: old_fee_to.clone(),
            new_fee_to: new_fee_to.clone(),
            old_fee_bps,
            new_fee_bps,
        }
        .publish(env);
    }

    pub fn pair_fee_override_set(
        env: &Env,
        pair: &Address,
        old_fee_bps: u32,
        new_fee_bps: u32,
        ledger: u32,
    ) {
        PairFeeOverrideSet {
            pair: pair.clone(),
            old_fee_bps,
            new_fee_bps,
            ledger,
        }
        .publish(env);
    }

    pub fn pair_lp_token_pause_changed(
        env: &Env,
        pair: &Address,
        setter: &Address,
        paused: bool,
    ) {
        PairLpTokenPauseChanged { pair: pair.clone(), setter: setter.clone(), paused }.publish(env);
    }

    pub fn pair_stale_threshold_changed(
        env: &Env,
        pair: &Address,
        setter: &Address,
        threshold: u32,
    ) {
        PairStaleThresholdChanged { pair: pair.clone(), setter: setter.clone(), threshold }
            .publish(env);
    }

    pub fn protocol_fee_collected(env: &Env, token: &Address, amount: i128) {
        ProtocolFeeCollected { token: token.clone(), amount }.publish(env);
    }

    pub fn proposal_created(
        env: &Env,
        id: u32,
        target: &Address,
        function: &Symbol,
        args: &Vec<Val>,
        proposed_at_ledger: u32,
    ) {
        ProposalCreated {
            id,
            target: target.clone(),
            function: function.clone(),
            args: args.clone(),
            proposed_at_ledger,
        }
        .publish(env);
    }

    pub fn proposal_queued(env: &Env, id: u32, target: &Address, queued_at_ledger: u32) {
        ProposalQueued { id, target: target.clone(), queued_at_ledger }.publish(env);
    }

    pub fn proposal_executed(env: &Env, id: u32, target: &Address, ledger: u32) {
        ProposalExecuted { id, target: target.clone(), ledger }.publish(env);
    }
}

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

const _: () = assert!(is_convention_symbol("initialized"));
const _: () = assert!(is_convention_symbol("pair_created"));
const _: () = assert!(is_convention_symbol("paused"));
const _: () = assert!(is_convention_symbol("unpaused"));
const _: () = assert!(is_convention_symbol("sync"));
const _: () = assert!(is_convention_symbol("pair_frozen_event"));
const _: () = assert!(is_convention_symbol("pair_unfrozen_event"));
const _: () = assert!(is_convention_symbol("fee_to_set"));
const _: () = assert!(is_convention_symbol("protocol_fee_updated"));
const _: () = assert!(is_convention_symbol("fee_to_setter_changed"));
const _: () = assert!(is_convention_symbol("pair_fee_override_set"));
const _: () = assert!(is_convention_symbol("pair_lp_token_pause_changed"));
const _: () = assert!(is_convention_symbol("pair_stale_threshold_changed"));
const _: () = assert!(is_convention_symbol("protocol_fee_collected"));
const _: () = assert!(is_convention_symbol("upgrade_proposed"));
const _: () = assert!(is_convention_symbol("upgrade_executed"));
const _: () = assert!(is_convention_symbol("upgrade_cancelled"));
const _: () = assert!(is_convention_symbol("proposal_created"));
const _: () = assert!(is_convention_symbol("proposal_queued"));
const _: () = assert!(is_convention_symbol("proposal_executed"));
