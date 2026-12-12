# Round 3.5: network optimization checkpoint

Status: **incomplete; not ready for performance or production acceptance**. Baseline is
`c7836511b735333639cd0c2bdc4aebb097136dfa`, branch `optimization/round35-network`.
The local source was audited without launching the official client. Previous evidence and
limitations are in [Round 3](round3-performance-audit.md), [replication audit](round-2/07-replication-audit.md),
[runtime architecture](round-2/integration/architecture.md), and [resource limits](resource-limits.md).
Some older reports describe pre-integration code: the current reliable backlog already has
per-peer and global byte limits.

## Pipeline and ownership

The game thread owns Session, World, the transport driver and authoritative state. Component
setters mark SyncVars dirty. On a send tick, `World::prepare_tick` visits network identities in
net-id order, skips unobserved/clean objects and serializes owner and observer payloads into
reused scratch and slot buffers. `rebuild_visible` maps observer IDs to ordered slots; a revision
change rebuilds this mapping. `ensure_packed` constructs one packed message per payload variant,
subject to the cache budget. Oversized or over-budget states use on-emit serialization, not a
drop. Executor results are checked and a failure falls back to authoritative encoding.
Ownership and visibility are recipient-specific. Destroy invalidates the slot; disconnect removes
observer entries. Initial spawn shares initial serialization among observers; late join walks the
live identities and sends spawn-start, individual spawns and spawn-finished in order. RPC routing
and owner/observer distinctions remain separate from this cache. FPC preparation has its own
recipient-specific path and scheduling; it is not represented by the synthetic test below.

`MirrorServer` writes packed messages and length prefixes into per-connection, per-channel
`Batcher`s. The tick drains these into owned `Transmit` buffers, then `NetDriver::pump` hands
bytes to `Host::send`. LiteNet copies data into packets, fragments large ordered/unordered
reliable messages, keeps a bounded reliable backlog and a fixed pending window, and clones
pending packets for send/retransmission. ACK processing releases charged bytes. The UDP host
uses a nonblocking receive budget, updates the host and calls `send_to` per queued datagram.
`WouldBlock` discards that transient datagram; reliable packets remain pending for retransmission.
The transport byte budget excludes Mirror batches, packet allocation overhead and other copies.
This map describes the reviewed paths, not a complete allocation or syscall profile.

The existing opt-in `TickRuntime` uses one shared bounded worker pool and scoped packing jobs;
the authoritative thread waits for the scope, validates and emits in order. The default remains
sequential. There is no independent asynchronous network snapshot/commit pipeline in this change.
Prior measurements showed workload-dependent worker regressions. Generation and world-revision
validation would be required before allowing work to outlive the current exclusive scope.

## Changes and evidence

* On scene clear the replication plan is replaced, freeing its slot, payload, packed, visibility,
  scratch and writer allocations. Its configured executor is retained. The test first failed on
  baseline with 64 retained slots and then passed; it also checks a fresh scene and executor.
  The separate spawn writer and players map are also reset; the extended test failed before
  that cleanup. This is a scene-boundary cleanup, not a proof of bounded process memory.
* `MirrorServer` computes channel thresholds and maximum message sizes once when the immutable
  MTU is validated. Previously `send_packed` calculated the limit on each message using a temporary
  allocated `NetworkWriter`. The limits, checks, batch ordering and protocol bytes are unchanged.
  This removes that allocation by construction; allocator counts have not been independently
  recorded. Tests compare limits across valid MTUs and live settings, plus existing byte-level
  differential tests.
* `NetDriver::pump` now disconnects the affected peer if transport rejects a reliable batch;
  an already-disconnected peer remains a no-op, and unreliable and sequenced handling is unchanged.
  A UDP test with a restricted fragment count failed before this change and passes after it.
  The existing queue-overflow disconnect remains in the transport. Mirror also disconnects the
  recipient when it rejects a malformed or oversized reliable message before the driver; invalid
  unreliable messages retain their previous drop behavior. A closing connection does not accept
  additional messages, cannot become ready again and queues only one disconnect. Dedicated tests
  failed before each fix. These disconnects are failure policies, not delivery or retry guarantees.
* A new loopback test uses 20 independent UDP sockets, reaches Mirror Ready and verifies 16
  ordered reliable messages at every client. The opt-in `udp_connection_count_stress` passed for
  1, 20, 50, 64, 100 and 200 independent sockets on loopback. It is not a gameplay, loss, soak,
  throughput or Unity test. The complete command appears in the verification table below.

No new worker pipeline or transport rewrite was accepted. Existing scoped parallel packing and
its sequential fallback remain unchanged.

## Preliminary matched comparison

`replication_compare_packed 950 64 100` on this worktree used the production packed Mirror
broadcast and verification, but no UDP. Each process performs 20 warm-up and 100 measured ticks.
There were three alternating pairs; another workspace test was running. Results are preliminary,
not an isolated acceptance measurement. Times are milliseconds.

| Pair | baseline p95 / p99 | candidate p95 / p99 |
| --- | ---: | ---: |
| 1 | 35.331 / 59.517 | 31.216 / 32.441 |
| 2 | 32.282 / 34.675 | 38.838 / 61.426 |
| 3 | 30.078 / 35.673 | 25.583 / 27.731 |
| Median of run percentiles | 32.282 / 35.673 | 31.216 / 32.441 |

Every run reported 6,080,000 entity messages, 218,880,000 serialized bytes, 225,116,800 wire
batch bytes and checksum `f4f50bccf9015d00`. Median p95 is 3.3% lower, well below the requested
20% target and too noisy to establish a performance improvement. The historic 22.75 ms p95 was
not reproduced under comparable isolated conditions. No 5% p99 control-case criterion has been
established. Separate binary hashes, process snapshot and raw logs are under
`D:/SLRusted-night/temp/network-round35/`; the baseline binary was built before either change,
and the candidate includes both. A later attempted isolated series stopped after its first baseline
run because another Cargo build appeared; that run's p95 was 21.258 ms and is not an accepted
comparison. Allocation counts, RSS, real UDP throughput, queue depth,
retransmissions, delivery latency and worker utilization were not measured in these runs.

## Open risks and continuation

* Mirror's batchers and `transmits` can accumulate before transport admission, with no demonstrated
  end-to-end memory bound or fair budget across clients. `Host::send` disconnects on reliable
  byte-budget overflow, but this does not bound earlier buffers or prove fairness.
* There is no dedicated reason-specific metric for the new disconnects. A complete policy needs
  sizing aligned with fragment limits, observable reasons, lifecycle and generation tests, and
  bounded queues. No claim of absence of every possible silent reliable loss is made here.
* Repeat paired isolated benchmarks with no competing heavy work, add control p99 cases and
  allocation profiling, and expand to 1/20/50/64/100/200 real protocol connections, the requested
  object counts and rates, movement, items, firing, churn, slow peers, loss, jitter and latency.
  Check sustained per-peer/global memory and recovery, UDP rates and reliable delivery.
* For local testing, only `schema/` and `world/` were copied from the existing private extraction
  into this worktree's ignored `data/`; no cache or keys were copied. Data-dependent test results
  still need inspection for conditional skips. Do not commit extracted files or keys.
* For integration, cherry-pick only reviewed local commits after Round 3 lands, resolve changes to
  `World::clear_scene`, `MirrorServer`, `NetDriver::pump` and tests, rerun workspace checks and isolate measurements.
  No push or merge was performed.

## Verification on the final code

All Cargo commands used `CARGO_TARGET_DIR=D:/SLRusted-night/target-network`,
`CARGO_BUILD_JOBS=2`, `CARGO_INCREMENTAL=0` and `--locked` where applicable.

| Check | Result |
| --- | --- |
| `cargo fmt --all -- --check` | Passed |
| `cargo clippy --locked --workspace --all-targets -- -D warnings` | Passed |
| `cargo test --locked --workspace --no-fail-fast` with private data and `SLRUSTED_TEST_DATA` | Passed; 1,861 passed, 0 failed, 3 ignored summed from 201 harness summaries. Tests that return early conditionally are not counted as ignored. |
| `cargo build --locked --release -p slrusted -p sl-bot` | Passed |
| `cargo test --locked -p sl-net --test loopback udp_connection_count_stress -- --ignored --nocapture` | Passed separately for all six socket counts; debug build, not a performance benchmark. |

Before the fixes, the new targeted tests reproduced scene-buffer retention, ignored transport
rejection, oversized Mirror reliable rejection, and continued sending after a disconnect was
queued. Tests pass after the fixes. The full data-backed workspace log is
`D:/SLRusted-night/temp/network-round35/workspace-test-with-data.log`; the release and final Clippy
logs are in the same directory. The private extracted inputs are excluded from Git.

## Integration order and conflict watch

These commits are ordered on top of `c783651` and have not been pushed or merged:

1. `6fe5f0d` — release replication-plan allocations on scene clear.
2. `7669505` — cache immutable Mirror channel limits.
3. `72e6665` — disconnect on rejected reliable transport batches; add UDP tests.
4. `f888dfc` — release the spawn writer and players map at scene clear.
5. `664a3a0` — disconnect on reliable messages rejected before transport admission.
6. `fd3f739` — add the opt-in UDP connection-count stress smoke.
7. `0a28b92` — prevent output and repeated disconnects for a closing connection.

Integrate Round 3 first, verify that its destination contains `c783651` or consciously reconcile
its dependencies, then cherry-pick these commits in order and include the report/documentation
commit. Review `World::clear_scene`, `MirrorServer::send_packed`, connection lifecycle,
`NetDriver::pump`, and the loopback tests against any newer Round 3 changes. README and PLAN
both need a manual combined status update. The Round 3 inventory and projectile branch tips
inspected here share merge-base `308bced` with this baseline; the Rapier branch shares `085c91c`.
Their committed diffs from those respective merge bases did not touch the files listed above at
the time of inspection, but their older bases differ from `c783651`; a direct baseline-to-branch
diff can therefore misleadingly show earlier baseline changes as removals. Branches may advance.

After integration, rerun formatting, strict workspace Clippy, workspace tests with private
extracted data, release build, the ignored UDP stress smoke, differential replication and the
explicit rejection/disconnect tests. Then run matched isolated performance/control cases and the
real-client checks below. See the unfinished queue, slow-client, worker and measurement items in
the previous section; none is accepted based on this checkpoint.

## Official-client checklist

The owner should verify on 14.2.9: initial join and late join, visibility and owner-only state,
spawn/despawn and restart, movement, weapon and item actions, RPC ordering and recipients,
reconnect, and a slow/lossy connection. Record desyncs, disconnects, queue limits and recovery.
The 20-client loopback test cannot establish official-client compatibility.
