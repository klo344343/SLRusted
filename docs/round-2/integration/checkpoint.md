# Round 2 checkpoint

**PARTIAL_INTEGRATION_WITH_BLOCKERS** on `integration/round-2`. Validated code HEAD
`9a44fa170599229f446d24c8e107a863e22f47e5`, compared against
`8543b9b3852277b30321ed0a0b20803c8413e80c`. The reporting commit adds documentation and aggregate
results. The [matrix](integration-matrix.md) pins all source SHAs. Components 01–08 and 10
are ancestors of the integration branch. The final audited 09 revision
`05f96679e3616d42a0716c31396d450c03b77d09` is recorded but held outside the candidate.

The main integration commit is `7ab73b2`. It connects the resource graph, wall-domain readiness,
scheduler admission and one bounded worker pool to disjoint EntityState packing and stamped
SCP-1853 linecasts. Legacy order, game timers, synchronous SLForge and stable physics remain
on the owner. Worker hardening landed as `d739976` and `9a44fa1`. Reliable byte admission
landed as `66c1606`. The LOS preparation and parity case landed as `854231f` and `2320fd4`.
See [architecture](architecture.md) for ownership, limits and monitor sources.

Validation completed with 1,772 passing workspace tests, 2 ignored, strict Clippy, formatting,
all four feature combinations, the fresh release build, real CLR fixture and offline bot smoke.
The [test report](test-results.md) lists data-dependent omissions and the fixed race found in the
initial run. The [benchmarks](benchmark-comparison.md) report both gains and regressions against
the same baseline and input data.

Next remaining gates are a safe spawn publication contract, a mandatory Stable physics fallback
with a bounded executor, and client acceptance. The tail and idle CPU regressions need further
profiling before changing default settings. See [remaining work](remaining-backlog.md) and
[client QA](client-qa.md). The release candidate and its reporting files are committed locally.
