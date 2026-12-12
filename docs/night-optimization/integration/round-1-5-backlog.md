# Round 1.5 backlog

## P0 — correctness and safety

1. Establish exclusive ABI ownership and callback lifetimes, protect repeated
   runtime start and shutdown, validate buffers, and test nested managed callbacks
   with real CLR fixtures. Fix immediate object-handle invalidation on destruction
   and same-ID recreation. Test service retries for duplicated mutations.
   **Status (29.11.2026, `opt/round15-01-slforge`): implemented and locally verified**
   in the SLForge safety branch; see [the report](../../round-1-5/01-slforge.md).
   Real-client QA and an end-to-end reconnect fixture remain open.
2. Add invalidation for external door and Tesla state mutations, then restore
   dirty tracking only with regressions for every mutation path and timer semantics.
3. Differentially test TickPlan invalidation and wire bytes across lifecycle,
   visibility, ownership and repeated preparation; quantify retained capacity.
4. Compare physics broad phase with the prior path on transformed and boundary
   geometry, dynamic updates, layer masks and triggers; run real client QA.
5. Add deterministic reset/WouldBlock tests and exercise burst handling together
   with reliable traffic, retransmission and update/flush progress.

## P1 — instrumentation and measured optimization

1. Bound profiling samples with explicit dropped-sample reporting; avoid collecting
   when no output is requested. Correct allocator availability and process wait
   semantics; handle out-of-order spans and measure profiling overhead.
2. Repair the replication benchmark to create actual observers, assert messages
   and bytes, and use identical monotonic workloads for baseline and optimized.
3. Repeat isolated baseline/optimized runs with immutable binaries and hashes;
   distinguish exact samples from histogram bucket upper bounds. Measure RSS,
   aggregate worker CPU, SLForge and managed GC where tools permit.
4. Investigate gameplay scratch capacity after peak load, firearm contexts,
   door-physics scans, elevators, timers, packet budgets and buffer reuse only
   after measurements justify the work.

Client QA, unchanged game timestep and wire compatibility remain release gates.
P0 items are required before accepting the corresponding unsafe or unverified
paths. In particular, restore dirty tracking only after its invalidation tests,
and activate the deferred SLForge safety implementation only after its ownership,
reentrancy and lifecycle issues are resolved. P1 items are optional optimization
work unless measurements or correctness findings raise their priority; reliable
benchmark instrumentation must precede performance claims.
