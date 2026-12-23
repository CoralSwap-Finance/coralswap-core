use soroban_sdk::contracterror;

#[contracterror]
#[derive(Copy, Clone, Debug, Eq, PartialEq, PartialOrd, Ord)]
#[repr(u32)]
pub enum RouterError {
    Expired = 300,
    InsufficientOutputAmount = 301,
    ExcessiveInputAmount = 302,
    InvalidPath = 303,
    PairNotFound = 304,
    IdenticalTokens = 305,
    ZeroAmount = 306,
    InsufficientLiquidity = 307,
    SlippageExceeded = 308,
    InternalError = 309,
    CommitNotFound = 310,
    CommitRevealTooEarly = 311,
    CommitHashMismatch = 312,
    NonceAlreadyUsed = 313,
    /// Dust amount below minimum-reserve policy floor (issue 393).
    DustAmount = 314,
    /// Commit expired past its reveal window (issue 389).
    CommitExpired = 315,
    /// Too many live commits (issue 389).
    TooManyCommits = 316,
    /// Invalid commit-config values (issue 389).
    InvalidCommitConfig = 317,
    /// Token ordering doesn't match pair's canonical order (issue #357).
    InvalidTokenOrder = 318,
    /// Exact-in swap moves the price past the caller's cap (issue #345).
    PriceImpactTooHigh = 319,
    /// Price-impact cap above 10_000 bps (100%) (issue #345).
    InvalidPriceImpactCap = 320,
    /// The pool's reserves at execution have moved further from the quote the
    /// amounts were computed from than `max_deviation_bps` allows (issue #328).
    ReserveDeviationExceeded = 321,
    /// `max_deviation_bps` above 10_000 (100%) (issue #328).
    InvalidDeviationBps = 322,
}
