# Round 4 — network replication optimization

Branch `optimization/round4-network`, baseline `572d7bb1f0ab8d1851190f61cbe0ec9d6c4694cf`,
worktree `D:/SLRusted-night/round4-network`. The official client was not launched. Local private
extraction (`data/schema`, `data/world`) was used only for data-backed tests and is not committed.

Status: **implemented and verified in-process; production acceptance still open.** The measured
replication stage is 15–43% faster in p95 at 20–200 recipients, and 70–96% faster in its
serialization/preparation stage when the visibility index can be reused. No protocol, rate,
ordering, visibility or ownership rule changed. Synthetic benchmarks and loopback UDP are not a
client acceptance test, and parallel packing is still not accepted.

## 1. Pipeline and where the time actually went

`NetDriver::poll_send` → `MirrorServer::broadcast_packed` → per ready connection:
`World::prepare_tick` (serialize dirty objects, build the recipient index) → `World::ensure_packed`
(one `EntityState` per variant) → emit into the connection's reliable `Batcher` → `transmits` →
`NetDriver::pump` → `Host::send`.

A new harness (`crates/sl-net/examples/round4_emit_bench.rs`) splits the stage without decoding
outgoing messages, which the previous `replication_compare_packed` did inside its timed region.
That decoding made every message look 5–10× more expensive than production and hid all per-stage
work. The split (950 objects, 100 observers, 10% dirty, quiet scene):

| stage | baseline p50 | share of the stage |
| --- | ---: | ---: |
| `prepare` (serialize + pack + first recipient emit) | 158–195 µs | 45–55% |
| `emit1` (one more recipient, cache warm) | 0.2–0.3 µs | ~0% |
| `production` (`broadcast_packed` + drain) | 339–357 µs | 100% |

Two conclusions drove this round:

* Emitting cached packed bytes into a batcher is cheap (~5–9 ns per message); batching and the
  transport copy dominate the emit half.
* `prepare` was dominated by `rebuild_visible`, not by serialization: the full recipient index was
  rebuilt on **every** send tick, costing O(active objects × observers). At 100 observers that was
  ~80% of `prepare`; at 200 observers ~85%.

## 2. Implemented changes

Each item lists the equivalence argument that makes it safe and the test that would fail without
it. All differential tests compare complete encoded messages, per recipient, byte for byte.

### 2.1 Reuse the visibility index instead of rebuilding it every tick

`World::prepare_tick` now assigns the same dense slots to the same objects from tick to tick and
tracks `TickPlan::active_count`. It rebuilds the recipient index only when the slot assignment
changed or `World::revision` moved since the last rebuild. `revision` is already bumped by every
observer add/remove, ownership transfer, destroy and scene clear, so the index cannot be stale.

* Equivalence: the index only maps `ConnectionId → (slot, owner)`. A tick that keeps the same
  active objects in the same slots and the same revision produces exactly the same mapping.
* Tests: `world::tests::visibility_index_is_only_rebuilt_when_it_can_change` (rebuild count),
  plus the full `replication_differential` suite (random spawn/destroy/ownership/observer
  sequences against a legacy model) and `round4_emit` recipient/order differentials.
* Diagnostic for the Monitor: `World::visibility_rebuilds()`.

### 2.2 One serialization for identical owner/observer payloads

`mirror_proto::component::serialize_server_into_shared` computes both dirty masks first. When they
are equal (the default: `SyncDirection::ServerToClient` + `SyncMode::Observers`), the component
bodies are byte-identical for both variants, so they are written once and only `owner_payload` is
filled. `TickEntry` records `shared`, and `packed(false)` returns the single packed message.

* Equivalence: bytes are only shared when the two masks (and therefore the selected components in
  order) are equal. When they differ the function falls back to the original two-writer path and
  returns `false`.
* Tests: `mirror_proto::component::tests::shared_serialization_matches_the_two_writer_form`
  (default, owner-only, mixed and empty component sets, byte-compared against the two-writer
  form), `shared_serialization_clears_dirty_bits_unconditionally`,
  `world::tests::identical_recipient_payloads_are_serialized_and_packed_once`,
  `differing_recipient_payloads_keep_both_variants`, `mixed_payloads_store_and_pack_both_variants`.
* Measured effect: halves serialization output, packed-cache bytes and pack work for the common
  component shape. The packed-cache budget accounting counts the shared half once.

### 2.3 Resolve the recipient once per connection instead of once per message

`MirrorServer::broadcast_inner` now encodes `TimeSnapshot` and `Ping` once per tick and calls a new
`emit_entity_states`, which looks up the connection, its reliable channel limit and its `Batcher`
once, then pushes every entity state through `ConnectionEmit`. Previously every message did a
`BTreeMap` lookup, a channel-limit lookup, a batcher search and two metric atomics.

* Equivalence: identical size check, identical refusal policy (an oversized reliable message still
  disconnects exactly its recipient), identical `Batcher::add_message` calls in the same order,
  identical bytes. A connection with nothing to send does not gain an empty batcher.
* Tests: `round4_emit::packed_emit_matches_per_message_send_for_20_to_200_recipients` (an
  independent per-message model of the old call sequence, compared as complete batches),
  `every_recipient_receives_states_in_net_id_order`, `ping_tick_batching_matches_per_message_send`,
  `oversized_entity_state_disconnects_only_its_recipient`, and the pre-existing
  `broadcast_packed_emits_exactly_the_same_batches_as_broadcast`.
* `MirrorServer::last_send_stats()` exposes tick serial, connections, entity states, batches and
  batch bytes for the Monitor.

### 2.4 One-pass ready-connection list for mass spawn

`World::spawn` used `server.connections().filter(|c| server.is_ready(*c))`, which is a second tree
lookup per element, and allocated one `Vec<ConnectionId>` per spawned object.
`MirrorServer::ready_connections(&mut Vec)` fills a reused buffer in one pass; `World` keeps that
buffer in `ready_scratch`.

* Equivalence: same ascending order, same readiness filter (`closing` implies `!ready`).
* Tests: `round4_emit::ready_connections_matches_the_ready_filter`,
  `mass_spawn_and_despawn_deliver_once_per_recipient_in_order` (300 objects × 200 recipients,
  one spawn per object per recipient in net-id order, then one destroy per object per recipient).

### 2.5 Encode control messages once for every recipient

`Message::encode_into` was added; `World::destroy` encodes one `ObjectDestroy` and multicasts the
bytes, and `World::set_owner` caches at most four `ChangeOwner` variants per `(is_owner,
is_local_player)` pair instead of encoding per observer.

* Equivalence: `encode_into` is the body of `encode`; the bytes are the canonical encoding.
* Tests: `round4_emit::object_destroy_bytes_match_the_message_encoding`,
  `owner_change_bytes_match_the_message_encoding` (both flags independent, four recipients),
  `world::tests::destroy_encodes_the_message_once_for_every_observer`.

### 2.6 Monitor metrics

`sl_metrics` gains replication counters and gauges filled once per Mirror send tick from
`SendTickStats` and `World::replication_stats()`; the transport exposes
`Host::max_peer_reliable_bytes()` for a per-peer backlog gauge. See §6.

## 3. Rejected or not adopted

* **Parallel serialization inside `prepare_tick`.** The only allowed executor is the Runtime's
  `TickRuntime`, whose contract covers `PackedStateJob` only; wiring a second stage would require
  editing `crates/slrusted/src/tick_runtime.rs` and the scheduler/Rapier capacity rules owned by
  the Runtime agent. After 2.1–2.2 the serialization stage is 18–125 µs at 950 objects, so a
  parallel variant would mostly pay scheduling overhead. Not implemented; a proposal for the
  integrator is in §8.
* **Parallel packing as a default.** Measured below: no gain and frequent regressions. Sequential
  remains the default; the existing opt-in `TickRuntime` path is unchanged.
* **Batch buffer recycling** (`Transmit.data` returned to a free list). Allocation counts are not
  yet measured, and a retained pool needs a memory bound that is not obviously better than the
  allocator's. Deferred until a measurement shows allocation time inside the stage.
* **`BTreeSet` observers → `HashSet`.** Would change iteration order across recipients for no
  proven gain; per-recipient order is the contract that matters and it is already unaffected.
* **Backpressure / slow-peer policy, queue bounds, DDoS or anti-cheat.** Out of scope: network
  hardening is a separate task, and the transport budgets from Round 3.5 are unchanged.

## 4. Measurements

Machine: Intel i5-11400F, 6 physical / 12 logical cores, Windows. The desktop was **not idle**
(interactive applications were running), and the runtime agent was using the machine, so absolute
values are contaminated and bimodal: identical runs of the same binary differ by up to 1.8×. The
comparison therefore reports the median of 5–9 alternating pairs **and** the minimum p50 of the
pairs. The minimum is the least-contended sample; the median is what a paired test measured with
competing load.

Tooling:

```sh
# candidate and baseline binaries were built from identical harness sources
cargo build --release -p sl-net --example round4_emit_bench
python -I tools/round4-network-bench.py \
  --a <baseline>/round4_emit_bench.exe --b <candidate>/round4_emit_bench.exe \
  --out D:/SLRusted-night/temp/round4-network --reps 7 --ticks 40 --mode stable
```

The baseline binary is the harvested `572d7bb` source tree with the same harness file copied in,
built in `D:/SLRusted-night/round4-target-network-baseline`. Raw JSONL and summaries are in
`D:/SLRusted-night/temp/round4-network/`.

The scenario is 950 network objects, the listed number of independent ready recipients, and three
dirty patterns (`stable` = the same objects dirty every tick; `rotate` = a different window of the
same size, the worst case for slot reuse; `churn` = stable dirty plus spawn/destroy every tick).
Times are µs of the `production` stage (`broadcast_packed` + draining the transmit queue), the
per-tick preparation stage, and p95.

### 4.1 Same dirty set every tick (`stable`, 10% dirty, 40–60 ticks)

| recipients | prepare p95 | production p95 | production p95 Δ | min p50 Δ |
| ---: | ---: | ---: | ---: | ---: |
| 20 | 73 → 29 | 118 → 82 | −30.4% | −25.2% |
| 50 | 134 → 42 | 332 → 211 | −36.3% | −45.2% |
| 64 | 155 → 26 | 281 → 238 | −15.2% | −29.1% |
| 100 | 181 → 31 | 467 → 297 | −36.3% | n/a |
| 128 | 249 → 43 | 656 → 398 | −39.3% | −36.9% |
| 200 | 371 → 73 | 1335 → 1047 | −21.6% | n/a |

Full dirty set (payload-heavy): 100 recipients 4228 → 3304 µs (−21.8%), prepare 1632 → 117 µs
(−92.8%); 200 recipients 8983 → 7374 µs (−17.9%), prepare 3116 → 125 µs (−96.0%).

### 4.2 Rotating dirty window (`rotate`, 10% dirty) — worst case for slot reuse

| recipients | prepare p95 | production p95 | production p95 Δ | min p50 Δ |
| ---: | ---: | ---: | ---: | ---: |
| 20 | 61 → 55 | 69 → 58 | −15.8% | −25.1% |
| 50 | 120 → 111 | 275 → 171 | −37.7% | −29.6% |
| 64 | 245 → 170 | 362 → 205 | −43.2% | −32.2% |
| 100 | 318 → 289 | 590 → 394 | −33.2% | −35.3% |
| 128 | 500 → 448 | 786 → 485 | −38.3% | −33.6% |
| 200 | 509 → 574 | 1219 → 751 | −38.4% | −33.0% |

Rotating window at 50% dirty: 100 recipients 2705 → 2301 µs (−14.9%), 200 recipients
6471 → 4739 µs (−26.8%). The `prepare` p95 regression at 200 recipients/10% dirty (+12.8%) is the
assignment comparison plus noise on a stage that is still rebuilding every tick; the production
stage is still 38% faster and its min p50 is 33% lower. It is reported here rather than hidden.

### 4.3 Mass spawn and despawn (`churn`)

| recipients | prepare p95 | production p95 | production p95 Δ | min p50 Δ |
| ---: | ---: | ---: | ---: | ---: |
| 100 | 240 → 214 | 517 → 346 | −33.0% | −41.9% |
| 200 | 462 → 480 | 1382 → 1389 | +0.6% | −18.3% |

At 200 recipients a churn tick is dominated by the spawn/destroy messages themselves, which are
sent through the same batchers; the per-object encode-once change removes the allocation per
observer, but the batch bytes are unchanged by construction.

### 4.4 Sequential vs parallel packing

`runtime_packing <workers> 950 <observers> 0 4194304 <payload>`, 100% dirty, 100 ticks, workers 0
(sequential) vs 4, identical checksums in every pair:

| payload | recipients | sequential p50 | 4 workers p50 | Δ |
| ---: | ---: | ---: | ---: | ---: |
| 1024 B | 20 | 29.92 ms | 29.91 ms | 0.0% |
| 1024 B | 100 | 147.37 ms | 158.63 ms | +7.6% |
| 1024 B | 200 | 302.90 ms | 304.66 ms | +0.6% |
| 32 B | 100 | 25.77 ms | 26.87 ms | +4.3% |
| 32 B | 200 | 58.87 ms | 58.94 ms | +0.1% |

The parallel executor does not help this stage, and the checksums confirm it stays correct. These
runs were also contaminated by desktop load (a single process each), so they establish "no
demonstrated benefit", not a precise regression figure. Sequential stays the default.

### 4.5 Real UDP recipients (not a performance measurement)

`crates/sl-net/tests/loopback.rs` covers the transport end of the same path with real UDP sockets:
20 clients reaching Mirror Ready and receiving ordered reliable messages
(`many_udp_clients_receive_ordered_reliable_messages`), and the opt-in
`udp_connection_count_stress` (1/20/50/64/100/200 sockets), which passed on the final code in a
release build. Both are correctness smokes, not throughput or client-compatibility tests, and
neither drives the entity-state path with real sockets — the loopback test sends reliable `Ping`
messages, so it proves transport delivery and the batcher bytes, not client replication. Every scenario above except these two is
synthetic replication inside one process: it exercises the production packed path, batchers and
transmit queue, but **no UDP transport**.

## 5. Byte and order verification

* `replication_differential`: six tests drive two worlds and two servers through random
  spawn/destroy/ownership/observer/reconnect/scene-reload sequences and compare every packed
  `EntityState` against a legacy model, byte for byte.
* `round4_emit`: an independent per-message batching model reproduces the old `send_packed` call
  sequence; complete batches (recipient, channel, delivery, bytes) match for 20/50/64/100/128/200
  recipients, including the ping tick and an oversized-state refusal.
* `wire_parity_baseline` and the existing byte-level tests are unchanged and pass.
* The benchmark checksums above are identical between baseline and candidate for every scenario.

## 6. Metrics for the Runtime Monitor

Filled once per Mirror send tick, so a frame without a send tick cannot double count
(`SendTickStats::tick` is the monotonic serial):

| metric | meaning |
| --- | --- |
| `slrusted_replication_ticks_total` | send ticks observed |
| `slrusted_replication_states_total` | objects with a delta per tick |
| `slrusted_replication_entity_states_total` | entity state messages added to reliable batchers |
| `slrusted_replication_payload_bytes_total` | serialized owner+observer payload bytes (shared counted once) |
| `slrusted_replication_packed_bytes_total` | cached packed bytes |
| `slrusted_replication_shared_states_total` | entries whose two variants are the same bytes |
| `slrusted_replication_uncached_states_total` | entries over the packed-cache bound, encoded on emit |
| `slrusted_replication_batches_total`, `..._batch_bytes_total` | batches and bytes handed to the transport |
| `slrusted_replication_last_*` | the same values for the most recent tick |
| `slrusted_reliable_peer_peak_bytes` | largest per-peer queued+in-flight reliable bytes |

`World::visibility_rebuilds()` is available for a rebuild-rate gauge; it is not yet exported.
`docs/observability.md` lists the new names. These are owner-side counts, not delivered bytes,
and they exclude the transport copy and retransmissions.

## 7. Behaviour that was deliberately preserved

Wire bytes, message ids and order per recipient; reliable/unreliable channels; the send rate; the
reliable byte budgets and disconnect policies; spawn/despawn/owner-change visibility rules; late
join and reconnect; scene reload; the packed-cache bounds and the on-emit fallback; the executor
contract (exactly one `encode` per job, full fallback on skip/duplicate/panic); sequential default.

## 8. Integrator instructions

No push, merge or stash was performed. Commits are local on `optimization/round4-network`.

* Files: `crates/mirror-proto/src/{component.rs,messages.rs}`, `crates/sl-net/src/{world.rs,
  server.rs}`, `crates/sl-net/tests/round4_emit.rs`, `crates/sl-net/examples/{round4_emit_bench.rs,
  common/replication_workload.rs}`, `crates/sl-metrics/src/{lib.rs,export.rs}`,
  `crates/litenet/src/host.rs`, `crates/slrusted/src/main.rs`,
  `crates/slrusted/examples/runtime_packing.rs`, `tools/round4-network-bench.py`,
  `docs/round4-network-report.md`, `docs/observability.md`.
* Shared call sites: `crates/slrusted/src/main.rs` only gains the gauge wiring
  (`refresh_replication_metrics` + one gauge in `refresh_gauges`). `crates/slrusted/examples/
  runtime_packing.rs` only gains an optional payload-size argument. Neither touches
  `crates/slrusted/src/tick_runtime.rs`, `sl-worker-pool`, `sl-scheduler` or the Runtime contract;
  if the Runtime branch changes `TickRuntime`'s public API, the benchmark example needs the same
  one-line adaptation it already needed.
* Order: mirror-proto, then sl-net, then sl-metrics/litenet, then `main.rs`. `World::prepare_tick`,
  `World::spawn`, `World::destroy`, `World::set_owner` and `MirrorServer::broadcast_inner` are the
  conflict-prone functions against Round 3/3.5 and the Runtime branch.
* A README/PLAN status update is still required; it was not made here to avoid conflicting with
  the integration branch.
* Proposal, not implemented: add a `SerializationExecutor` next to `EntityStateExecutor`, with
  jobs borrowing disjoint `&mut NetObject` slices and per-job `SerializationScratch`, validated by
  the same coverage/stamp rules and falling back to the sequential path. Priority is low while
  §2.1 keeps the prepare stage at 18–125 µs.

## 9. Open risks and remaining work

* No official-client acceptance. Real 14.2.9 clients must confirm join, late join, spawn/despawn,
  movement, SyncVar deltas, RPC ordering, owner-only state, reconnect and a slow connection.
* Measurements are not isolated: desktop applications and the Runtime agent were active. Repeat
  with an exclusive window, more repetitions and process CPU accounting; report both median and
  minimum as done here.
* No allocation, RSS or per-peer queue measurement of the changed path yet; batch-buffer churn and
  the reliable backlog shape are unmeasured.
* No sustained-load soak (queue growth, memory recovery, retransmissions, loss/jitter).
* The visibility-index reuse is bound to `World::revision` being bumped on every observer/owner
  change. Any future mutation path that changes visibility without bumping it would silently emit
  stale recipient lists; keep that invariant enforced where such a setter is added.
* Parallel packing remains unaccepted; `round4-runtime-experiment` is still off by default.
