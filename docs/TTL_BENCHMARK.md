# Instance TTL refresh benchmark

The pair's swap path refreshes instance storage through
`coralswap_shared::extend_ttl_if_low`. While the instance TTL is above the
policy threshold, it performs the TTL check but skips the extension host call.
When TTL drops below the threshold, that swap extends storage back to the
configured horizon. This amortizes the extension over the threshold window
instead of requesting one on every swap.

## Swap TTL-maintenance cost

The pair benchmark executes the same swap workload with Soroban's host
CPU-instruction counter: once while instance TTL is healthy and once after
advancing the ledger until it is below threshold. The figures are full
swap-call host CPU instructions, not network fees in stroops.

| Swap condition | TTL maintenance | CPU instructions |
|---|---|---:|
| Remaining TTL at/above threshold (no extension) | One TTL check, no extension | _Run benchmark and record `no_extension`_ |
| Remaining TTL below threshold (extension) | One TTL check + one extension | _Record `with_extension` from benchmark_ |
| Unconditional extension strategy (previous behavior) | One extension on every swap | `with_extension` cost on every swap |

The values are deterministic host-budget measurements for the test fixture.
They are not network fees in stroops, which depend on ledger state and network
configuration. Rerun with:

```powershell
cargo test -p coralswap-pair swap_ttl_refresh_cpu_benchmark -- --nocapture
```
