use crate::errors::RouterError;
use coralswap_shared::{quote_input_amount, quote_output_amount, QuoteError, BPS_DENOMINATOR};
use soroban_sdk::{contractclient, Address, Env, Map, Vec};

#[contractclient(name = "FactoryClient")]
#[allow(dead_code)]
pub trait FactoryInterface {
    fn get_pair(env: Env, token_a: Address, token_b: Address) -> Option<Address>;
    fn create_pair(env: Env, token_a: Address, token_b: Address) -> Address;
    fn fee_to_setter(env: Env) -> Option<Address>;
    fn is_pair(env: Env, pair: Address) -> bool;
}

#[contractclient(name = "PairClient")]
#[allow(dead_code)]
pub trait PairInterface {
    fn burn(env: Env, to: Address) -> (i128, i128);
    fn deposit_lp(env: Env, from: Address, amount: i128);
    fn mint(env: Env, to: Address) -> i128;
    fn lp_token(env: Env) -> Address;
    fn swap(env: Env, amount_a_out: i128, amount_b_out: i128, to: Address);
    fn get_reserves(env: Env) -> (i128, i128, u64);
    fn get_current_fee_bps(env: Env) -> u32;
    fn get_effective_fee_bps(env: Env) -> (u32, bool);
}

#[contractclient(name = "TokenClient")]
#[allow(dead_code)]
pub trait TokenInterface {
    fn transfer(env: Env, from: Address, to: Address, amount: i128);
    fn balance(env: Env, id: Address) -> i128;
}

/// Maps the shared quote error onto the router's error codes.
fn map_quote_error(err: QuoteError) -> RouterError {
    match err {
        QuoteError::ZeroAmount => RouterError::ZeroAmount,
        QuoteError::Dust => RouterError::DustAmount,
        QuoteError::InsufficientLiquidity | QuoteError::Overflow | QuoteError::InvalidFee => {
            RouterError::InsufficientLiquidity
        }
    }
}

/// Computes output amount for an exact input swap.
///
/// Thin wrapper over [`coralswap_shared::quote_output_amount`] — the single
/// quote implementation shared with the pair. `fee_bps` must already be the
/// pair's effective fee (see [`get_pair_reserves_and_fee`]).
#[allow(dead_code)]
pub fn get_amount_out(
    _env: &Env,
    amount_in: i128,
    reserve_in: i128,
    reserve_out: i128,
    fee_bps: u32,
) -> Result<i128, RouterError> {
    quote_output_amount(amount_in, reserve_in, reserve_out, fee_bps).map_err(map_quote_error)
}

/// Computes input amount required for an exact output swap.
///
/// Thin wrapper over [`coralswap_shared::quote_input_amount`]. `fee_bps` must
/// already be the pair's effective fee (see [`get_pair_reserves_and_fee`]).
#[allow(dead_code)]
pub fn get_amount_in(
    _env: &Env,
    amount_out: i128,
    reserve_in: i128,
    reserve_out: i128,
    fee_bps: u32,
) -> Result<i128, RouterError> {
    quote_input_amount(amount_out, reserve_in, reserve_out, fee_bps).map_err(map_quote_error)
}

/// Given some amount of an asset and pair reserves,
/// returns equivalent amount of the other asset.
///
/// Formula:
/// amount_b = (amount_a * reserve_b) / reserve_a
#[allow(dead_code)]
pub fn quote(amount_a: i128, reserve_a: i128, reserve_b: i128) -> Result<i128, RouterError> {
    if amount_a <= 0 {
        return Err(RouterError::ZeroAmount);
    }

    if reserve_a <= 0 || reserve_b <= 0 {
        return Err(RouterError::InsufficientLiquidity);
    }

    let amount_b =
        amount_a.checked_mul(reserve_b).ok_or(RouterError::InsufficientLiquidity)? / reserve_a;

    Ok(amount_b)
}

/// Sorts token addresses into canonical lexicographic order.
#[allow(dead_code)]
pub fn sort_tokens(
    token_a: &Address,
    token_b: &Address,
) -> Result<(Address, Address), RouterError> {
    if token_a == token_b {
        return Err(RouterError::IdenticalTokens);
    }

    let (token_0, token_1) = if token_a < token_b {
        (token_a.clone(), token_b.clone())
    } else {
        (token_b.clone(), token_a.clone())
    };

    Ok((token_0, token_1))
}

/// Computes optimal deposit amounts for liquidity provision.
pub fn compute_optimal_amounts(
    amount_a_desired: i128,
    amount_b_desired: i128,
    amount_a_min: i128,
    amount_b_min: i128,
    reserve_a: i128,
    reserve_b: i128,
) -> Result<(i128, i128), RouterError> {
    if reserve_a == 0 && reserve_b == 0 {
        return Ok((amount_a_desired, amount_b_desired));
    }

    let amount_b_optimal =
        amount_a_desired.checked_mul(reserve_b).ok_or(RouterError::InsufficientLiquidity)?
            / reserve_a;

    if amount_b_optimal <= amount_b_desired {
        if amount_b_optimal < amount_b_min {
            return Err(RouterError::SlippageExceeded);
        }
        Ok((amount_a_desired, amount_b_optimal))
    } else {
        let amount_a_optimal =
            amount_b_desired.checked_mul(reserve_a).ok_or(RouterError::InsufficientLiquidity)?
                / reserve_b;

        if amount_a_optimal < amount_a_min {
            return Err(RouterError::SlippageExceeded);
        }

        Ok((amount_a_optimal, amount_b_desired))
    }
}

/// Retrieves pair address from factory and validates that it is a registered pair.
pub fn get_pair_address(
    env: &Env,
    factory: &Address,
    token_a: &Address,
    token_b: &Address,
) -> Result<Address, RouterError> {
    let factory_client = FactoryClient::new(env, factory);
    let pair = factory_client.get_pair(token_a, token_b).ok_or(RouterError::PairNotFound)?;
    if !factory_client.is_pair(&pair) {
        return Err(RouterError::PairNotFound);
    }
    Ok(pair)
}

fn pair_cache_key(_env: &Env, token_a: &Address, token_b: &Address) -> (Address, Address) {
    if token_a < token_b {
        (token_a.clone(), token_b.clone())
    } else {
        (token_b.clone(), token_a.clone())
    }
}

pub fn get_pair_address_cached(
    env: &Env,
    factory: &Address,
    token_a: &Address,
    token_b: &Address,
    cache: &mut Map<(Address, Address), Address>,
) -> Result<Address, RouterError> {
    let key = pair_cache_key(env, token_a, token_b);
    if let Some(pair) = cache.get(key.clone()) {
        return Ok(pair);
    }
    let pair = get_pair_address(env, factory, token_a, token_b)?;
    cache.set(key, pair.clone());
    Ok(pair)
}

#[derive(Clone)]
pub struct HopQuote {
    pub pair: Address,
    pub reserve_in: i128,
    pub reserve_out: i128,
    pub fee_bps: u32,
}

/// Returns (reserve_in, reserve_out, fee_bps) for a swap of token_in → token_out
/// via the pair at the given address. Determines direction by sorting tokens.
pub fn get_pair_reserves_and_fee(
    env: &Env,
    pair: &Address,
    token_in: &Address,
    token_out: &Address,
) -> Result<(i128, i128, u32), RouterError> {
    let pair_client = PairClient::new(env, pair);
    let (reserve_a, reserve_b, _) = pair_client
        .try_get_reserves()
        .map_err(|_| RouterError::PairNotFound)?
        .map_err(|_| RouterError::PairNotFound)?;
    if reserve_a <= 0 || reserve_b <= 0 || reserve_a.checked_mul(reserve_b).is_none() {
        return Err(RouterError::InsufficientLiquidity);
    }
    let (fee_bps, _is_override) = pair_client
        .try_get_effective_fee_bps()
        .map_err(|_| RouterError::PairNotFound)?
        .map_err(|_| RouterError::PairNotFound)?;
    if fee_bps > 100 {
        return Err(RouterError::PairNotFound);
    }

    let (token_0, _) = sort_tokens(token_in, token_out)?;
    if *token_in == token_0 {
        Ok((reserve_a, reserve_b, fee_bps))
    } else {
        Ok((reserve_b, reserve_a, fee_bps))
    }
}

pub fn resolve_hop(
    env: &Env,
    factory: &Address,
    token_in: &Address,
    token_out: &Address,
    cache: &mut Map<(Address, Address), HopQuote>,
) -> Result<HopQuote, RouterError> {
    let key = pair_cache_key(env, token_in, token_out);
    if let Some(hop) = cache.get(key.clone()) {
        let (token_0, _) = sort_tokens(token_in, token_out)?;
        if *token_in == token_0 {
            return Ok(hop);
        }
        return Ok(HopQuote { pair: hop.pair, reserve_in: hop.reserve_out, reserve_out: hop.reserve_in, fee_bps: hop.fee_bps });
    }
    let pair = get_pair_address(env, factory, token_in, token_out)?;
    let (reserve_in, reserve_out, fee_bps) = get_pair_reserves_and_fee(env, &pair, token_in, token_out)?;
    // Store canonical direction (token0->token1) so reverse lookups can flip.
    let (token_0, _) = sort_tokens(token_in, token_out)?;
    let canonical = if *token_in == token_0 {
        HopQuote { pair: pair.clone(), reserve_in, reserve_out, fee_bps }
    } else {
        HopQuote { pair: pair.clone(), reserve_in: reserve_out, reserve_out: reserve_in, fee_bps }
    };
    cache.set(key, canonical);
    Ok(HopQuote { pair, reserve_in, reserve_out, fee_bps })
}

/// Computes output amounts and resolves hops once for a path.
pub fn get_path_amounts_out_resolved(
    env: &Env,
    factory: &Address,
    path: &Vec<Address>,
    amount_in: i128,
) -> Result<(Vec<i128>, Vec<HopQuote>), RouterError> {
    let hops = crate::path_guard::validate_path(path)?;
    let mut amounts = Vec::new(env);
    let mut resolved: Vec<HopQuote> = Vec::new(env);
    let mut cache: Map<(Address, Address), HopQuote> = Map::new(env);
    let mut current_amount = amount_in;
    for i in 0..hops {
        let token_in = path.get(i).unwrap();
        let token_out = path.get(i + 1).unwrap();
        let hop = resolve_hop(env, factory, &token_in, &token_out, &mut cache)?;
        current_amount = get_amount_out(env, current_amount, hop.reserve_in, hop.reserve_out, hop.fee_bps)?;
        amounts.push_back(current_amount);
        resolved.push_back(hop);
    }
    Ok((amounts, resolved))
}

pub fn get_path_amounts_out(
    env: &Env,
    factory: &Address,
    path: &Vec<Address>,
    amount_in: i128,
) -> Result<Vec<i128>, RouterError> {
    Ok(get_path_amounts_out_resolved(env, factory, path, amount_in)?.0)
}

/// Computes minimum required output for each hop to achieve a global minimum output.
pub fn get_path_minimums_resolved(
    env: &Env,
    path: &Vec<Address>,
    amount_out_min: i128,
    hops_resolved: &Vec<HopQuote>,
) -> Result<Vec<i128>, RouterError> {
    let hops = crate::path_guard::validate_path(path)?;
    let mut min_amounts = Vec::new(env);
    let mut current_min_output = amount_out_min;
    for i in (0..hops).rev() {
        let hop = hops_resolved.get(i).unwrap();
        min_amounts.insert(0, current_min_output);
        current_min_output = if current_min_output <= 0 {
            0
        } else {
            get_amount_in(env, current_min_output, hop.reserve_in, hop.reserve_out, hop.fee_bps)?
        };
    }
    Ok(min_amounts)
}

pub fn get_path_minimums(
    env: &Env,
    factory: &Address,
    path: &Vec<Address>,
    amount_out_min: i128,
) -> Result<Vec<i128>, RouterError> {
    let hops_n = crate::path_guard::validate_path(path)?;
    let mut cache: Map<(Address, Address), HopQuote> = Map::new(env);
    let mut resolved: Vec<HopQuote> = Vec::new(env);
    for i in 0..hops_n {
        resolved.push_back(resolve_hop(env, factory, &path.get(i).unwrap(), &path.get(i + 1).unwrap(), &mut cache)?);
    }
    get_path_minimums_resolved(env, path, amount_out_min, &resolved)
}

pub fn get_path_price_impact_bps_resolved(
    _env: &Env,
    path: &Vec<Address>,
    amount_in: i128,
    amount_out: i128,
    hops_resolved: &Vec<HopQuote>,
) -> Result<u32, RouterError> {
    let hops = crate::path_guard::validate_path(path)?;
    let mut ideal = amount_in;
    for i in 0..hops {
        let hop = hops_resolved.get(i).unwrap();
        let net_in = ideal
            .checked_mul(BPS_DENOMINATOR - hop.fee_bps as i128)
            .ok_or(RouterError::InsufficientLiquidity)?
            / BPS_DENOMINATOR;
        ideal = net_in
            .checked_mul(hop.reserve_out)
            .ok_or(RouterError::InsufficientLiquidity)?
            / hop.reserve_in;
    }
    if ideal <= 0 || amount_out >= ideal {
        return Ok(0);
    }
    let impact = (ideal - amount_out)
        .checked_mul(BPS_DENOMINATOR)
        .ok_or(RouterError::InsufficientLiquidity)?
        / ideal;
    Ok(if impact > BPS_DENOMINATOR { BPS_DENOMINATOR as u32 } else { impact as u32 })
}

pub fn get_path_price_impact_bps(
    env: &Env,
    factory: &Address,
    path: &Vec<Address>,
    amount_in: i128,
    amount_out: i128,
) -> Result<u32, RouterError> {
    let hops = crate::path_guard::validate_path(path)?;
    let mut cache: Map<(Address, Address), HopQuote> = Map::new(env);
    let mut resolved: Vec<HopQuote> = Vec::new(env);
    for i in 0..hops {
        resolved.push_back(resolve_hop(env, factory, &path.get(i).unwrap(), &path.get(i + 1).unwrap(), &mut cache)?);
    }
    get_path_price_impact_bps_resolved(env, path, amount_in, amount_out, &resolved)
}
