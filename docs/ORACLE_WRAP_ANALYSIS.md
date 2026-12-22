# Oracle Cumulative Price Overflow-Window Analysis

Analysis for issue #331 covering `i128` wrapping accumulation in `contracts/pair/src/oracle/mod.rs`.

## 1. Accumulation Formula and Width

`update_cumulative_prices` accumulates integer spot prices per elapsed ledger using `i128` wrapping arithmetic (`i128::MAX = 2^127 - 1 = 170,141,183,460,469,231,731,687,303,715,884,105,727`):

```rust
let price_a_delta = (reserve_b / reserve_a).wrapping_mul(time_elapsed as i128);
let price_b_delta = (reserve_a / reserve_b).wrapping_mul(time_elapsed as i128);
oracle_state.price_a_cumulative = oracle_state.price_a_cumulative.wrapping_add(price_a_delta);
```

Assuming ~5 seconds per Soroban ledger (`~6,307,200` ledgers/year):

| Pair Reserve Ratio (`reserve_b / reserve_a`) | Delta per Ledger | Ledgers to Wrap (`i128::MAX`) | Years to Wrap |
|---|---|---|---|
| `1 : 1` (`1`) | `1` | `~1.70 x 10^38` | `~2.70 x 10^31` |
| `100 : 1` (`100`) | `100` | `~1.70 x 10^36` | `~2.70 x 10^29` |
| `10^7 : 1` (`10_000_000`) | `10^7` | `~1.70 x 10^31` | `~2.70 x 10^24` |
| `10^14 : 1` (`10^14`) | `10^14` | `~1.70 x 10^24` | `~2.70 x 10^17` |

## 2. `consult_twap` Wrap Semantics and Consumer Guidance

1. **On-chain `consult_twap`:** Uses `wrapping_sub` for both interval difference (`latest - interpolated`) and linear interpolation (`end - start`). As long as the true cumulative delta within a single `MAX_TWAP_WINDOW` (`86,400` ledgers) is `<= i128::MAX` (and `<= i128::MAX / MAX_TWAP_WINDOW` during interpolation), `consult_twap` recovers the exact positive average even when `price_a_cumulative` crosses from `i128::MAX` into `i128::MIN`.
2. **Off-chain / insight consumers:** Consumers reading raw `OracleState` samples must also use two's-complement wrapping subtraction (`(latest_a as i128).wrapping_sub(start_a as i128)`). Naive checked/signed subtraction across the wrap boundary yields a large negative number (or overflows).
3. **Double-wrap / extreme delta degradation:** If a single window were ever to wrap more than once (`true_delta > 2^127 - 1`), `wrapping_sub` aliases modulo `2^128`, which cannot be distinguished from a smaller delta without wider arithmetic (`u256`/`i256`).
