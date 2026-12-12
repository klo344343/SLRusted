# Round 2 benchmark comparison

Baseline `8543b9b3852277b30321ed0a0b20803c8413e80c`. Candidate
`9a44fa170599229f446d24c8e107a863e22f47e5`. The release builds were separate. Testing used the
local Windows 11 host with an i5-11400F, 6 physical cores, 12 logical processors and 32 GiB RAM.
The 33 extracted input files matched by SHA-256. There were no competing Cargo builds or tests
during measurement. The [CSV](benchmark-comparison.csv) contains the aggregate results.

Most cases use one process warm-up per side and three alternating measured pairs. The existing
harnesses also keep their own inner warm-ups. Timings use the median of per-run statistics.
The Windows process CPU clock is coarse for short runs. Peak working set includes startup.
The single hybrid physics pair and the independent query, spawn and worker overhead runs are
exploratory. Raw logs and transient scripts were kept outside the repository.

## Default candidate versus baseline

The session harness uses synthetic movement with seed 12345 and 300 updates at 60 Hz. The frame
histogram excludes the separately measured Mirror send phase. The mixed case adds 500 simulated
physics pickups while holding the same tick count. The ordinary 20/64/100 cases matched batched
byte totals. The mixed case had the same final object and body counts, but batched bytes varied
within both revisions. The median was 4,308,581 versus 4,313,505 bytes.

| Session | Baseline p50 / p95 / p99 (ms) | Candidate p50 / p95 / p99 (ms) |
| --- | --- | --- |
| 20 players | 0.128 / 0.128 / 0.181 | 0.128 / 0.181 / 0.256 |
| 64 players | 0.512 / 0.724 / 0.817 | 0.512 / 0.724 / 1.008 |
| 100 players | 1.024 / 1.440 / 1.440 | 1.024 / 1.448 / 1.448 |
| 20 players, 500 pickups | 0.724 / 5.792 / 7.755 | 0.724 / 5.792 / 8.146 |

The 20-player and 64-player tails regressed in these samples. The 100-player p95 was stable
within the histogram resolution, while the separately measured send p99 rose from 0.128 to
0.181 ms. The duration and workload are insufficient to estimate real-client capacity.

Mirror A/B uses 950 objects, 64 ready observers and 100 measured send ticks. The four
scenarios matched message counts, serialized bytes, wire bytes and checksums in every sample.
The timings include the packed production broadcast, Mirror batching and verification. The
harness ends before UDP transmission.

| Replication load | Baseline p95 / p99 (ms) | Candidate p95 / p99 (ms) | p95 change |
| --- | --- | --- | --- |
| Clean | 0.061 / 0.064 | 0.068 / 0.089 | +11.5% |
| 10% dirty | 2.235 / 2.323 | 2.053 / 2.174 | −8.1% |
| 100% dirty | 22.923 / 24.153 | 20.375 / 23.163 | −11.1% |
| 10% dirty with 1% object churn | 2.760 / 3.247 | 2.208 / 2.978 | −20.0% |

Other paired checks:

- The live offline server was sampled for five seconds after the collision world was ready,
  with no clients and the default runtime. Across three pairs, median process CPU rose from
  0.531 s to 0.688 s (+29.4%), and peak working set rose from 164.7 MiB to 165.5 MiB. The CPU
  direction was consistent across the three short pairs. The cause and long-run magnitude remain
  open.
- The 200-object idle-state harness averaged 32.172 µs per update on baseline and 30.779 µs
  on candidate. Both performed 1,100 allocations and produced the same SyncVar fingerprint.
- The hybrid physics smoke with animated doors matched all ten state fingerprints. The one
  run per side covers the stable backend and supports a parity smoke observation only.
- The synchronous Rust → CLR → Rust probe measured 14.53 ns/call on both sides. The benchmark
  covers the FFI crossing and its small probe payload. The production plugin event bus was
  exercised separately by the CLR tests.

## Worker-assisted packing

The benchmark feeds the production adapter 100 timed ticks of 1 KiB dirty states for a single
observer. The sequential control and worker modes share the candidate binary. Every variant
matched the corresponding sequential checksum, messages and wire bytes.

| Objects | Workers requested | p50 / p95 / p99 (ms) |
| --- | --- | --- |
| 128 | 0 / sequential | 0.219 / 0.271 / 0.288 |
| 128 | 1 | 0.250 / 0.303 / 0.364 |
| 128 | 2 | 0.240 / 0.263 / 0.309 |
| 128 | 4 | 0.254 / 0.272 / 0.301 |
| 128 | 6 | 0.325 / 0.370 / 0.387 |
| 128 | 8 | 0.300 / 0.341 / 0.410 |
| 128 | 12 | 0.345 / 0.416 / 0.484 |
| 512 | 0 / sequential | 0.986 / 1.178 / 1.297 |
| 512 | 2 | 0.899 / 1.045 / 1.220 |
| 512 | 4 | 0.924 / 0.968 / 1.060 |
| 2,048 | 0 / sequential | 4.616 / 4.984 / 5.458 |
| 2,048 | 2 | 4.745 / 5.461 / 5.892 |
| 2,048 | 4 | 4.727 / 5.529 / 5.756 |

The best measured 512-object p95 was 17.8% lower with four workers. The 128-object median and
the 2,048-object tail were slower with offload. Requested counts of eight and twelve ran with
a maximum quota of six on this CPU. The CSV includes executed jobs and batches to distinguish
offload from owner fallback. The default remains sequential.

The existing worker submit/wait overhead harness completed 2,048 trivial jobs. One run took
1.11 ms sequentially, 2.14 ms with one worker, 2.75 ms with two, 4.53 ms with four and 10.40 ms
with eight. These costs include submission and joining. The 06 query smoke exercised indexed
queries and compared results using its own temporary-thread executor. The server's persistent LOS
adapter still needs a timing run. The spawn smoke used synthetic SyncVars in Mirror buffers with
two observers. Client prefab creation remains an open measurement.

## Reproduction and open measurements

Build the same release example names with `tools/run-locked.ps1` in the two worktrees at the
recorded revisions. The CSV specifies workload sizes. Use `session_bench --players N --ticks
300 --tickrate 60` and add `--pickups 500 --physics` for the mixed case. Use
`replication_compare_packed 950 64 DIRTY` and append `0 1` for the churn case. For the worker
sweep, run `runtime_packing WORKERS OBJECTS 1` in the candidate. The FFI probe requires each
revision's managed host built with .NET 8. See the [test report](test-results.md) for the
scope of CLR and transport validation.

Sustained mixed load, ownership-change cost, worker-assisted LOS timing, client prefab creation
and actual 100–128 TPS remain open. The idle CPU regression and the session tail regressions
need longer round-controlled profiling. See the [remaining work](remaining-backlog.md).
