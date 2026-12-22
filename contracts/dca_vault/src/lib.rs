#![cfg_attr(not(test), no_std)]
use soroban_sdk::{contract, contracterror, contractimpl, contracttype, Address, Env, Vec};

pub const MAX_PAGE_SIZE: u32 = 50;

#[contracterror]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum DcaError {
    InvalidAmount = 1,
    InvalidInterval = 2,
    ScheduleNotFound = 3,
    NotOwner = 4,
    NotActive = 5,
}

#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScheduleStatus {
    Active,
    Cancelled,
    Completed,
}

#[contracttype]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Schedule {
    pub id: u64,
    pub owner: Address,
    pub token_in: Address,
    pub token_out: Address,
    pub amount_per_execution: i128,
    pub remaining_balance: i128,
    pub interval_seconds: u64,
    pub next_execution_time: u64,
    pub status: ScheduleStatus,
}

#[contracttype]
#[derive(Clone)]
enum DataKey {
    NextId,
    Schedule(u64),
    UserSchedules(Address),
}

#[contract]
pub struct DcaVault;

#[contractimpl]
impl DcaVault {
    pub fn create_schedule(
        env: Env,
        owner: Address,
        token_in: Address,
        token_out: Address,
        amount_per_execution: i128,
        total_amount: i128,
        interval_seconds: u64,
    ) -> Result<u64, DcaError> {
        owner.require_auth();
        if amount_per_execution <= 0 || total_amount < amount_per_execution {
            return Err(DcaError::InvalidAmount);
        }
        if interval_seconds == 0 {
            return Err(DcaError::InvalidInterval);
        }
        let id: u64 = env.storage().instance().get(&DataKey::NextId).unwrap_or(0);
        let now = env.ledger().timestamp();
        let schedule = Schedule {
            id,
            owner: owner.clone(),
            token_in,
            token_out,
            amount_per_execution,
            remaining_balance: total_amount,
            interval_seconds,
            next_execution_time: now.saturating_add(interval_seconds),
            status: ScheduleStatus::Active,
        };
        env.storage().persistent().set(&DataKey::Schedule(id), &schedule);
        let mut ids: Vec<u64> = env
            .storage()
            .persistent()
            .get(&DataKey::UserSchedules(owner.clone()))
            .unwrap_or_else(|| Vec::new(&env));
        ids.push_back(id);
        env.storage().persistent().set(&DataKey::UserSchedules(owner), &ids);
        env.storage().instance().set(&DataKey::NextId, &(id + 1));
        Ok(id)
    }

    pub fn cancel_schedule(env: Env, owner: Address, id: u64) -> Result<(), DcaError> {
        owner.require_auth();
        let mut s: Schedule = env
            .storage()
            .persistent()
            .get(&DataKey::Schedule(id))
            .ok_or(DcaError::ScheduleNotFound)?;
        if s.owner != owner {
            return Err(DcaError::NotOwner);
        }
        if s.status != ScheduleStatus::Active {
            return Err(DcaError::NotActive);
        }
        s.status = ScheduleStatus::Cancelled;
        env.storage().persistent().set(&DataKey::Schedule(id), &s);
        Ok(())
    }

    /// Active schedules for `user`, paginated over active results.
    /// `limit` is capped at MAX_PAGE_SIZE to bound compute.
    pub fn get_schedules(env: Env, user: Address, offset: u32, limit: u32) -> Vec<Schedule> {
        let mut out = Vec::new(&env);
        if limit == 0 {
            return out;
        }
        let limit = limit.min(MAX_PAGE_SIZE);
        let ids: Vec<u64> = env
            .storage()
            .persistent()
            .get(&DataKey::UserSchedules(user))
            .unwrap_or_else(|| Vec::new(&env));
        let mut skipped = 0u32;
        for id in ids.iter() {
            if out.len() >= limit {
                break;
            }
            if let Some(s) = env.storage().persistent().get::<_, Schedule>(&DataKey::Schedule(id)) {
                if s.status != ScheduleStatus::Active || s.remaining_balance <= 0 {
                    continue;
                }
                if skipped < offset {
                    skipped += 1;
                    continue;
                }
                out.push_back(s);
            }
        }
        out
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use soroban_sdk::testutils::{Address as _, Ledger};
    fn setup() -> (Env, DcaVaultClient<'static>, Address, Address, Address) {
        let env = Env::default();
        env.mock_all_auths();
        env.ledger().set_timestamp(1_000);
        let id = env.register(DcaVault, ());
        let c = DcaVaultClient::new(&env, &id);
        (env.clone(), c, Address::generate(&env), Address::generate(&env), Address::generate(&env))
    }
    #[test]
    fn returns_only_users_active_with_details() {
        let (_e, c, user, tin, tout) = setup();
        let a = c.create_schedule(&user, &tin, &tout, &10, &100, &60);
        c.create_schedule(&user, &tin, &tout, &5, &50, &120);
        let other = Address::generate(&_e);
        c.create_schedule(&other, &tin, &tout, &1, &10, &60);
        c.cancel_schedule(&user, &a);
        let got = c.get_schedules(&user, &0, &10);
        assert_eq!(got.len(), 1);
        let s = got.get(0).unwrap();
        assert_eq!(s.remaining_balance, 50);
        assert_eq!(s.next_execution_time, 1_120);
        assert_eq!(s.status, ScheduleStatus::Active);
    }
    #[test]
    fn pagination_and_cap() {
        let (_e, c, user, tin, tout) = setup();
        for _ in 0..60 {
            c.create_schedule(&user, &tin, &tout, &1, &10, &60);
        }
        assert_eq!(c.get_schedules(&user, &0, &1000).len(), MAX_PAGE_SIZE);
        assert_eq!(c.get_schedules(&user, &55, &10).len(), 5);
        assert_eq!(c.get_schedules(&user, &60, &10).len(), 0);
        assert_eq!(c.get_schedules(&user, &0, &0).len(), 0);
    }
    #[test]
    fn empty_for_unknown_user() {
        let (e, c, _u, _a, _b) = setup();
        assert_eq!(c.get_schedules(&Address::generate(&e), &0, &10).len(), 0);
    }
}
