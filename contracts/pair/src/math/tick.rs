//! Tick math for concentrated liquidity (issue #192).
//!
//! A tick `i` stands for the price `1.0001^i` (token1 per token0). Positions
//! and swaps work with its square root in Q64.96 fixed point:
//!
//! ```text
//! sqrt_ratio_x96(i) = sqrt(1.0001^i) * 2^96
//! ```
//!
//! The square root is the canonical form because the price itself spans
//! `2^-128 ..= 2^128` over the tick range and cannot be held in one fixed-point
//! word, while its square root always fits in 160 bits.
//!
//! # Algorithm
//! `get_sqrt_ratio_at_tick` decomposes `|tick|` into bits and multiplies a
//! Q128.128 accumulator by the precomputed factor `sqrt(1.0001^-(2^k)) * 2^128`
//! for every set bit `k`, then inverts the result for positive ticks. This is
//! the Uniswap V3 `TickMath` construction; the constants and the
//! `MIN_SQRT_RATIO` / `MAX_SQRT_RATIO` endpoints are byte-identical to it, so
//! prices interoperate with off-chain tooling built for V3 pools.
//!
//! # Safety
//! All arithmetic is on `ethnum::U256` with checked multiplication. The
//! accumulator never exceeds `2^128` (every factor is below `2^128`), so a
//! product is always below `2^256`; the checks make that invariant explicit
//! instead of relying on wrapping. Out-of-range inputs return an error, never
//! panic.
//!
//! # Accuracy
//! Results are rounded up and were checked against a 100-digit reference of
//! `sqrt(1.0001^tick) * 2^96` (random sample, 400 ticks per band):
//!
//! | `|tick|` up to | worst relative error |
//! |---------------:|---------------------:|
//! |        100,000 | < 2e-27              |
//! |        443,636 | < 5e-20              |
//! |        887,272 | < 6e-11              |
//!
//! The error grows towards the ends of the range because the accumulator keeps
//! fewer significant bits there; at `MAX_TICK` it is the exact V3 endpoint.

#![allow(dead_code)] // library for the concentrated-liquidity pool; not yet wired in

use ethnum::U256;

/// Lowest tick: `1.0001^MIN_TICK` is just above `2^-128`.
pub const MIN_TICK: i32 = -887_272;
/// Highest tick: `1.0001^MAX_TICK` is just below `2^128`.
pub const MAX_TICK: i32 = -MIN_TICK;

/// `get_sqrt_ratio_at_tick(MIN_TICK)`.
pub const MIN_SQRT_RATIO: U256 = U256::from_words(0, 4_295_128_739);
/// `get_sqrt_ratio_at_tick(MAX_TICK)` =
/// 1461446703485210103287273052203988822378723970342 (160 bits).
pub const MAX_SQRT_RATIO: U256 =
    U256::from_words(0xFFFD_8963, 0xEFD1_FC6A_5064_8849_5D95_1D52_6398_8D26);

/// `2^96`, the Q64.96 representation of 1.0 (the sqrt ratio at tick 0).
pub const Q96: U256 = U256::from_words(0, 1 << 96);

/// Q128.128 factors `sqrt(1.0001^-(2^k)) * 2^128` for `k = 0..20`.
const BIT_FACTORS: [u128; 20] = [
    0xfffc_b933_bd6f_ad37_aa2d_162d_1a59_4001,
    0xfff9_7272_373d_4132_59a4_6990_580e_213a,
    0xfff2_e50f_5f65_6932_ef12_357c_f3c7_fdcc,
    0xffe5_caca_7e10_e4e6_1c36_24ea_a094_1cd0,
    0xffcb_9843_d60f_6159_c9db_5883_5c92_6644,
    0xff97_3b41_fa98_c081_472e_6896_dfb2_54c0,
    0xff2e_a164_66c9_6a38_43ec_78b3_26b5_2861,
    0xfe5d_ee04_6a99_a2a8_11c4_61f1_969c_3053,
    0xfcbe_86c7_900a_88ae_dcff_c83b_479a_a3a4,
    0xf987_a725_3ac4_1317_6f2b_074c_f781_5e54,
    0xf339_2b08_22b7_0005_940c_7a39_8e4b_70f3,
    0xe715_9475_a2c2_9b74_43b2_9c7f_a6e8_89d9,
    0xd097_f3bd_fd20_22b8_845a_d8f7_92aa_5825,
    0xa9f7_4646_2d87_0fdf_8a65_dc1f_90e0_61e5,
    0x70d8_69a1_56d2_a1b8_90bb_3df6_2baf_32f7,
    0x31be_135f_97d0_8fd9_8123_1505_542f_cfa6,
    0x09aa_508b_5b7a_84e1_c677_de54_f3e9_9bc9,
    0x005d_6af8_dedb_8119_6699_c329_225e_e604,
    0x0000_2216_e584_f5fa_1ea9_2604_1bed_fe98,
    0x0000_0000_048a_1703_91f7_dc42_444e_8fa2,
];

/// Why a tick-math input was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TickMathError {
    /// The tick is outside `MIN_TICK..=MAX_TICK`.
    TickOutOfBounds,
    /// The sqrt ratio is outside `MIN_SQRT_RATIO..MAX_SQRT_RATIO`.
    SqrtRatioOutOfBounds,
    /// An intermediate exceeded 256 bits. Unreachable for valid input; kept so
    /// the arithmetic stays checked rather than wrapping.
    Overflow,
}

/// `Ok(())` when `tick` is inside `MIN_TICK..=MAX_TICK`.
pub fn check_tick(tick: i32) -> Result<(), TickMathError> {
    if (MIN_TICK..=MAX_TICK).contains(&tick) {
        Ok(())
    } else {
        Err(TickMathError::TickOutOfBounds)
    }
}

/// `sqrt(1.0001^tick) * 2^96`, rounded up.
pub fn get_sqrt_ratio_at_tick(tick: i32) -> Result<U256, TickMathError> {
    check_tick(tick)?;
    let abs_tick = tick.unsigned_abs();

    let mut ratio = if abs_tick & 1 != 0 { U256::from(BIT_FACTORS[0]) } else { U256::ONE << 128 };
    for (bit, factor) in BIT_FACTORS.iter().enumerate().skip(1) {
        if abs_tick & (1 << bit) != 0 {
            ratio = ratio.checked_mul(U256::from(*factor)).ok_or(TickMathError::Overflow)? >> 128;
        }
    }

    // `ratio` is sqrt(1.0001^-|tick|) in Q128.128; a positive tick wants the
    // reciprocal. `ratio` is never zero: each factor keeps it above 2^63.
    if tick > 0 {
        ratio = U256::MAX / ratio;
    }

    // Q128.128 -> Q64.96, rounding up so the result never understates the price.
    let rounded_up = if ratio & U256::from(u32::MAX) == U256::ZERO { 0u8 } else { 1u8 };
    Ok((ratio >> 32) + U256::from(rounded_up))
}

/// The greatest tick whose sqrt ratio is `<= sqrt_ratio_x96`.
///
/// Accepts `MIN_SQRT_RATIO <= sqrt_ratio_x96 < MAX_SQRT_RATIO`, as V3 does: the
/// result is always a tick a price can sit in, so it is at most `MAX_TICK - 1`.
/// Found by binary search over [`get_sqrt_ratio_at_tick`], which is
/// monotonic, so the answer is exact by construction (21 iterations).
pub fn get_tick_at_sqrt_ratio(sqrt_ratio_x96: U256) -> Result<i32, TickMathError> {
    if sqrt_ratio_x96 < MIN_SQRT_RATIO || sqrt_ratio_x96 >= MAX_SQRT_RATIO {
        return Err(TickMathError::SqrtRatioOutOfBounds);
    }
    // Invariant: ratio(low) <= sqrt_ratio_x96 < ratio(high).
    let (mut low, mut high) = (MIN_TICK, MAX_TICK);
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if get_sqrt_ratio_at_tick(mid)? <= sqrt_ratio_x96 {
            low = mid;
        } else {
            high = mid;
        }
    }
    Ok(low)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u(decimal: &str) -> U256 {
        U256::from_str_radix(decimal, 10).unwrap()
    }

    #[test]
    fn bounds_are_symmetric_and_match_the_v3_range() {
        assert_eq!(MIN_TICK, -887_272);
        assert_eq!(MAX_TICK, 887_272);
        assert_eq!(MIN_SQRT_RATIO, u("4295128739"));
        assert_eq!(MAX_SQRT_RATIO, u("1461446703485210103287273052203988822378723970342"));
        assert!(MAX_SQRT_RATIO < U256::ONE << 160, "fits in 160 bits");
    }

    #[test]
    fn endpoints_and_zero_are_exact() {
        assert_eq!(get_sqrt_ratio_at_tick(MIN_TICK), Ok(MIN_SQRT_RATIO));
        assert_eq!(get_sqrt_ratio_at_tick(MAX_TICK), Ok(MAX_SQRT_RATIO));
        assert_eq!(get_sqrt_ratio_at_tick(0), Ok(Q96));
    }

    #[test]
    fn out_of_range_ticks_are_refused_not_panicking() {
        for tick in [MIN_TICK - 1, MAX_TICK + 1, i32::MIN, i32::MAX] {
            assert_eq!(get_sqrt_ratio_at_tick(tick), Err(TickMathError::TickOutOfBounds));
            assert_eq!(check_tick(tick), Err(TickMathError::TickOutOfBounds));
        }
        assert_eq!(check_tick(MIN_TICK), Ok(()));
        assert_eq!(check_tick(MAX_TICK), Ok(()));
    }

    /// `ceil(sqrt(1.0001^tick) * 2^96)`, computed with Python's `decimal` at
    /// 100 significant digits.
    const REFERENCE: &[(i32, &str)] = &[
        (-887_272, "4295128739"),
        (-524_288, "327099227039063107"),
        (-500_000, "1101692437043807371"),
        (-262_144, "160982827401375763736069"),
        (-98_765, "567978745392885444464551635"),
        (-1, "79224201403219477170569942574"),
        (0, "79228162514264337593543950336"),
        (1, "79232123823359799118286999568"),
        (2, "79236085330515764027303304732"),
        (12_345, "146870458338965608271414022015"),
        (500_000, "5697689776495288729098254599936056708425"),
        (887_272, "1461446703485210103244672773810124308346321380903"),
    ];

    #[test]
    fn matches_a_high_precision_reference_within_the_documented_bounds() {
        for &(tick, exact) in REFERENCE {
            let exact = u(exact);
            let got = get_sqrt_ratio_at_tick(tick).unwrap();
            // Rounded up: never below floor(exact) = ceil(exact) - 1.
            assert!(got + U256::ONE >= exact, "tick {tick}: below the exact value");
            let error = if got > exact { got - exact } else { exact - got };
            // Relative error bound for the tick's band (see the module docs),
            // as error * 10^k <= exact.
            let k: u32 = match tick.unsigned_abs() {
                0..=100_000 => 26,
                100_001..=443_636 => 19,
                _ => 10,
            };
            assert!(
                error * U256::from(10u8).pow(k) <= exact,
                "tick {tick}: error {error} over 1e-{k} of {exact}"
            );
        }
    }

    /// Exact outputs for every single-bit tick `±2^k`, from an independent
    /// big-integer implementation of the same algorithm whose factors were
    /// checked against `sqrt(1.0001^-(2^k)) * 2^128` at 100 digits (and which
    /// reproduces both V3 endpoints). Each entry exercises exactly one factor,
    /// so a typo in any of them fails here.
    const SINGLE_BIT: &[(i32, &str)] = &[
        (1, "79232123823359799118286999568"),
        (-1, "79224201403219477170569942574"),
        (2, "79236085330515764027303304732"),
        (-2, "79220240490215316061937756561"),
        (4, "79244008939048815603706035062"),
        (-4, "79212319258289487113226433917"),
        (8, "79259858533276714757314932306"),
        (-8, "79196479170490597288862688491"),
        (16, "79291567232598584799939703905"),
        (-16, "79164808496886665658930780292"),
        (32, "79355022692464371645785046467"),
        (-32, "79101505139923049997807806615"),
        (64, "79482085999252804386437311142"),
        (-64, "78975050245229982702767995060"),
        (128, "79736823300114093921829183327"),
        (-128, "78722746600537056721934508530"),
        (256, "80248749790819932309965073893"),
        (-256, "78220554859095770638340573244"),
        (512, "81282483887344747381513967012"),
        (-512, "77225761753129597550065289037"),
        (1_024, "83390072131320151908154831282"),
        (-1_024, "75273969370139069689486932538"),
        (2_048, "87770609709833776024991924139"),
        (-2_048, "71517125791179246722882903168"),
        (4_096, "97234110755111693312479820774"),
        (-4_096, "64556580881331167221767657720"),
        (8_192, "119332217159966728226237229891"),
        (-8_192, "52601903197458624361810746400"),
        (16_384, "179736315981702064433883588728"),
        (-16_384, "34923947901690145425342545399"),
        (32_768, "407748233172238350107850275305"),
        (-32_768, "15394552875315951095595078918"),
        (65_536, "2098478828474011932436660412518"),
        (-65_536, "2991262837734375505310244437"),
        (131_072, "55581415166113811149459800483534"),
        (-131_072, "112935262922445818024280874"),
        (262_144, "38992368544603139932233054999993536"),
        (-262_144, "160982827401375763736069"),
        (524_288, "19190206568837448476620805525116361302670"),
        (-524_288, "327099227039063107"),
    ];

    #[test]
    fn every_bit_factor_is_exact() {
        for &(tick, expected) in SINGLE_BIT {
            assert_eq!(get_sqrt_ratio_at_tick(tick), Ok(u(expected)), "tick {tick}");
        }
    }

    #[test]
    fn sqrt_ratio_is_strictly_monotonic_across_the_range() {
        let mut previous = get_sqrt_ratio_at_tick(MIN_TICK).unwrap();
        let mut tick = MIN_TICK;
        while tick < MAX_TICK {
            tick = (tick + 7_919).min(MAX_TICK);
            let current = get_sqrt_ratio_at_tick(tick).unwrap();
            assert!(current > previous, "not increasing at {tick}");
            previous = current;
        }
    }

    #[test]
    fn negating_a_tick_inverts_the_price() {
        // ratio(t) * ratio(-t) == 2^192 up to rounding, for a spread of ticks.
        let q192 = U256::ONE << 192;
        for t in [1, 2, 17, 1_000, 65_536, 200_000, 443_636] {
            let product = get_sqrt_ratio_at_tick(t).unwrap() * get_sqrt_ratio_at_tick(-t).unwrap();
            let diff = if product > q192 { product - q192 } else { q192 - product };
            assert!(diff * U256::from(10u8).pow(15) <= q192, "tick {t}: product off by {diff}");
        }
    }

    #[test]
    fn tick_at_sqrt_ratio_inverts_sqrt_ratio_at_tick() {
        for t in [MIN_TICK, -500_000, -98_765, -2, -1, 0, 1, 2, 12_345, 500_000, MAX_TICK - 1] {
            let ratio = get_sqrt_ratio_at_tick(t).unwrap();
            assert_eq!(get_tick_at_sqrt_ratio(ratio), Ok(t), "exact ratio of tick {t}");
            // Anything strictly between two tick ratios belongs to the lower tick.
            let next = get_sqrt_ratio_at_tick(t + 1).unwrap();
            assert_eq!(
                get_tick_at_sqrt_ratio(next - U256::ONE),
                Ok(t),
                "just below tick {}",
                t + 1
            );
        }
    }

    #[test]
    fn tick_at_sqrt_ratio_refuses_out_of_range_prices() {
        assert_eq!(get_tick_at_sqrt_ratio(MIN_SQRT_RATIO), Ok(MIN_TICK));
        assert_eq!(get_tick_at_sqrt_ratio(MAX_SQRT_RATIO - U256::ONE), Ok(MAX_TICK - 1));
        for bad in [U256::ZERO, MIN_SQRT_RATIO - U256::ONE, MAX_SQRT_RATIO, U256::MAX] {
            assert_eq!(get_tick_at_sqrt_ratio(bad), Err(TickMathError::SqrtRatioOutOfBounds));
        }
    }
}
