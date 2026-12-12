# Round 1.5 — Agent 04: bounded, opt-in profiling

This report covers `crates/sl-profiling`, the profiling feature wiring, the
measurement points added at subsystem boundaries, and the reproducible overhead
harness. It is a measurement and correctness pass, not a performance claim about
the game server or the official client. No game client was launched, and no
protocol, tick rate, gameplay rule, SLForge transport or Rapier default was
changed.

## Result

- The `profiling` feature now only provides capability. Recording starts only
  through `collector::start_collection(...)` or `ReportGuard::new(Some(dir), ...)`.
  The server opens a session only when `SLRUSTED_PROFILE_OUT` is set.
- Raw span storage is bounded by a session cap (default `100_000`, hard cap
  `1_000_000`). Samples beyond the cap are counted as `dropped_samples`; draining
  does not restore capacity. Completed records from exited threads survive until
  a drain, then empty thread collectors are pruned from the registry.
- The allocator snapshot separates compile-time availability from actual
  installation. The counting allocator is never installed by the library or by
  the normal server. Copy counters are explicitly labelled as call-site counters,
  and allocation counters are explicitly labelled as Rust global-allocator-only.
- The external process harness no longer exports a fabricated `wait_ns`. It
  exports signed `wall_minus_cpu_ns`, states that CPU is aggregate process CPU,
  and marks `wait.measured = false`.
- Out-of-order `SpanGuard` destruction is deferred until open children close;
  those records carry `out_of_order: true` instead of corrupting parent accounting.
- P1 spans were added at network, serialization, replication, gameplay,
  movement, weapons, inventory, effects, doors, elevators, generators, physics
  query, Rapier step and SLForge console-invocation boundaries. All are behind
  `#[cfg(feature = "profiling")]` and do not change behaviour.

## Public semantics and output

Schema changed to `sl-profiling/2`; the harness schema is
`sl-profile-harness/2`. Both CSV and JSON export:

- exact nearest-rank p50/p95/p99 over **retained** samples;
- `dropped_samples`, `complete`, `sample_limit` and `out_of_order_spans`;
- `percentile_scope: "retained_samples_only"`;
- per-thread `wait_ns` defined as wall minus that thread's CPU time (a span
  upper bound, not process wait);
- allocator `feature_available`, `installed`, `active`, `census`, `copy_scope`.

The normal server never reports `installed: true`; only a dedicated profiling
binary can declare `CountingAllocator` and call
`mark_counting_allocator_installed()`. Therefore a server profiling report must
not be read as a managed/native allocation census. Likewise
`copy_operations: 0` means no explicitly instrumented copy call site fired; it
does not mean the process performed no copies.

Environment variables used by the server:

| Variable | Effect |
|---|---|
| `SLRUSTED_PROFILE_OUT` | Enables both report output and collection; unset means no collection at all |
| `SLRUSTED_PROFILE_MAX_SAMPLES` | Session retention cap, clamped to `1_000_000`; default `100_000` |
| `SLRUSTED_PROFILE_FRAME_DEADLINE_MS` | Optional `frame` wall deadline; misses appear in the CSV |

Example:

```powershell
cargo build --release -p slrusted --features profiling
$env:SLRUSTED_PROFILE_OUT = 'target/profile'
$env:SLRUSTED_PROFILE_MAX_SAMPLES = '100000'
./target/release/slrusted.exe --offline
```

The two files are written on scope exit as `target/profile/slrusted.json` and
`target/profile/slrusted.csv`; use a fresh output directory for each run to keep
earlier reports.

## P0 defects and regressions

| Defect | Fix | Regression |
|---|---|---|
| Unbounded raw samples | Session-wide reservation counter; cap enforced before pushing a record | `session_cap_drops_samples_instead_of_growing_the_buffer`, `zero_limit_discards_every_sample`, `configured_limit_is_clamped_to_the_hard_cap` |
| Dropping was invisible | `dropped_samples()` and `RecordBatch::dropped_samples` exported in CSV/JSON | `csv_and_json_expose_dropped_samples`, `csv_rows_mark_exact_percentiles_and_completeness` |
| Feature implied collection | `collection_enabled()` is distinct from `is_enabled()`; `begin()` is inactive until a session starts | `collection_is_not_implied_by_the_feature`, `disabled_build_has_no_collected_records` |
| Finished-thread records lost / registry growth | Registry keeps records through thread exit; `collect_records()` prunes empty collectors | `completed_thread_records_remain_available_after_join`, `finished_threads_are_pruned_after_drain` |
| Allocator availability confused with installation | `feature_available`, `installed`, `active`, `census`, `copy_scope` separated | `feature_and_installed_allocator_are_reported_separately`, `disabled_build_does_not_claim_an_active_allocator`, `copy_counter_is_explicit` |
| Process `wall - CPU` presented as wait | Harness exports signed `wall_minus_cpu_ns` only; `wait.measured = false`; in-process wait stays per-thread | `wall_minus_cpu_is_signed_and_not_named_wait`, `runs_csv_labels_the_signed_difference`, `report_json_keeps_the_signed_difference_negative` |
| Out-of-order guard destruction | Parent finalization deferred; `out_of_order` flag on affected records | `out_of_order_guard_does_not_corrupt_the_stack`, `unwind_drops_nested_spans_and_keeps_the_stack_usable` |
| Nested spans / thread exit | Child CPU subtraction and TLS teardown handled without panics or guessed parents | `nested_spans_record_inclusive_and_exclusive_cpu`, `sleeping_span_reports_wait_separately_from_cpu` |
| Malformed JSON metadata | JSON parsed in tests; collection state emitted as a real boolean object | `json_is_parseable_and_declares_collection_state`, `report_json_has_valid_metadata_objects` |
| FILETIME unit bug | 100 ns ticks converted to ns with saturation; implementation preserved from integration | `filetime_ticks_are_converted_to_nanoseconds`, `process_cpu_by_pid_tracks_work` |

The FILETIME fix and completed-thread retention from the earlier integration pass
were preserved. The process-CPU spin in one clock test was extended from 25 ms to
250 ms to remove flakiness on coarse Windows CPU clocks; that is a test change,
not a clock change.

## P1 measurement points

These are single RAII spans at subsystem boundaries. No branching, ordering,
allocation strategy or gameplay value was changed.

| Area | Scope | Placement |
|---|---|---|
| Frame / main loop | `frame`, `net_poll`, `events`, `net_send`, `round_build`, `auth_fixed`, `game_tick`, `preauth` | `crates/slrusted/src/main.rs` |
| Network receive | `network_receive` | `litenet::Host::receive` |
| Packet parse | `packet_parse` | `litenet::Host::process_packet`, `mirror_proto::Message::decode` |
| Serialization | `serialization` | `mirror_proto::Message::encode` |
| Event dispatch | `event_dispatch` | `sl_plugin_api::EventBus::dispatch` |
| Replication preparation | `replication_prepare` | `sl_net::World::prepare_tick` |
| Gameplay | `gameplay` | `Session::update_with_doors` |
| Movement | `movement` | `sl-game/src/session/movement.rs` |
| Weapons | `weapons` | `sl-game/src/session/firearms.rs` |
| Inventory | `inventory` | `Inventory::update_with_contexts` |
| Effects | `effects` | `Effects::advance` |
| Doors | `doors` | `Doors::update` |
| Elevators | `elevators` | `sl-game/src/elevators.rs` |
| Generators | `generators` | `Generators::update_inner` |
| Physics queries | `physics_query` | Six public query entry points in `sl-physics/src/lib.rs` |
| Rapier stepping | `rapier_step` | Fixed-step body integration in `sl-physics/src/dynamics.rs` |
| Network send | `net_send` | `UdpHost::flush` and the main-loop send phase |
| SLForge invocation | `plugin_dispatch` | Console `slforge ...` command in `main.rs` |

`slforge-inprocess` and `production.rs` were deliberately not touched: they are
owned by Agent 01 and still have unresolved ownership/reentrancy issues. The
span above measures only the console dispatch boundary.

## Overhead measurement

Workload: `crates/sl-profiling/examples/common/mod.rs`, 20,000 iterations × four
nested/sequential spans = **80,000 spans**, plus one small heap allocation per
iteration. Every variant runs the same code; only build features, environment and
the allocator wrapper differ. The harness starts a fresh child process for each
run, performs 2 warmups and 10 measured runs, and exports exact nearest-rank
percentiles. The measured wall interval includes process spawn and wait.

Binaries were debug builds in separate Cargo target directories:
`target/agent04-off` (no feature) and `target/agent04-on`
(`--features profiling`). Artifacts are in `target/perf/agent04-overhead/`.
These are microbenchmarks only: they are not server throughput, client latency,
tick stability or a speedup claim.

Wall time per measured run (ns; p95, p99 and max coincide because n = 10):

| Variant | Feature / settings | Dropped per run | p50 | p95 / p99 / max | Mean | p50 vs feature-off |
|---|---|---:|---:|---:|---:|---:|
| `feature-off` | no feature, no collection | 0 | 14,508,300 | 16,134,300 | 14,642,480 | 1.00× |
| `feature-on-no-collect` | feature on, no session | 0 | 15,679,700 | 17,920,200 | 15,928,360 | 1.08× |
| `collect-1000` | session cap 1,000 | 79,000 | 88,724,600 | 109,730,200 | 91,584,770 | 6.12× |
| `collect-10000` | session cap 10,000 | 70,000 | 100,786,600 | 122,592,200 | 102,871,200 | 6.95× |
| `collect-100000` | session cap 100,000 | 0 | 100,464,300 | 111,720,800 | 101,649,520 | 6.93× |
| `alloc-counters` | counting allocator installed | n/a | 17,000,400 | 21,263,100 | 17,524,800 | 1.17× |

Interpretation, limited to this workload:

- Compiling the feature in but not collecting costs about 1.17 ms p50, roughly
  14.6 ns per generated span. This is the steady-state cost of the instrumented
  call sites and the inactive guard branch.
- Active collection costs about 74–86 ms p50. Retaining records allocates
  strings and stores full `SpanRecord`s; this is **not** a negligible constant
  overhead and must not be enabled by default on a production server.
- Smaller caps are slightly faster here because they stop retaining earlier;
  they do not make collection cheap. `dropped_samples` makes the resulting
  percentiles incomplete and the exported `complete` field is `false`.
- The counting-allocator variant is ~1.08× slower than the feature-on variant
  and ~1.17× slower than feature-off. Its stderr reported, on every run:
  `allocator=installed allocations=20006 bytes_allocated=640805 copy_operations=0`.
  `copy_operations=0` is expected: no workload call site invokes `count_copy`.

CPU values are present in the CSV/JSON files but Windows process CPU is quantized
to 15.625 ms ticks here; they are not used for the ratios above. The harness
records `wall_minus_cpu_ns` as a signed diagnostic, never as wait time.
The `harness_profiling_feature` field describes the harness binary itself; it
cannot observe the benchmarked child's compile-time features.

Reproduce after a clean build:

```powershell
$env:RUSTFLAGS = ''
./tools/run-locked.ps1 -Executable cargo -CommandArguments @('build','-p','sl-profiling','--bin','sl-profile-harness','--example','profiling_overhead') -TargetDirectory 'target/agent04-off'
./tools/run-locked.ps1 -Executable cargo -CommandArguments @('build','-p','sl-profiling','--features','profiling','--examples') -TargetDirectory 'target/agent04-on'

$harness = (Resolve-Path 'target/agent04-off/debug/sl-profile-harness.exe').Path
$off = (Resolve-Path 'target/agent04-off/debug/examples/profiling_overhead.exe').Path
$on = (Resolve-Path 'target/agent04-on/debug/examples/profiling_overhead.exe').Path
$alloc = (Resolve-Path 'target/agent04-on/debug/examples/profiling_alloc_overhead.exe').Path
$out = 'target/perf/agent04-overhead'

& $harness --out $out --label feature-off --warmup 2 --repeat 10 --raw -- $off 20000
& $harness --out $out --label feature-on-no-collect --warmup 2 --repeat 10 --raw -- $on 20000
& $harness --out $out --label collect-1000 --warmup 2 --repeat 10 --raw --env SLRUSTED_PROFILE_COLLECT=1 --env SLRUSTED_PROFILE_MAX_SAMPLES=1000 -- $on 20000
& $harness --out $out --label collect-10000 --warmup 2 --repeat 10 --raw --env SLRUSTED_PROFILE_COLLECT=1 --env SLRUSTED_PROFILE_MAX_SAMPLES=10000 -- $on 20000
& $harness --out $out --label collect-100000 --warmup 2 --repeat 10 --raw --env SLRUSTED_PROFILE_COLLECT=1 --env SLRUSTED_PROFILE_MAX_SAMPLES=100000 -- $on 20000
& $harness --out $out --label alloc-counters --warmup 2 --repeat 10 --raw -- $alloc 20000
```

## ETW / WPR workflow (prepared, not executed here)

`wpr.exe` and `wpa.exe` are available on this machine (`wpr -profiles` lists
`CPU`, `Network`, `Heap`, `VirtualAllocation`, `ResidentSet`, `DotNET` and
others). No ETW trace was collected in this round. For the owner's client run:

1. Build a dedicated instrumented binary and set `SLRUSTED_PROFILE_OUT` plus the
   sample cap. Keep the trace and the profiling report from the same run.
2. Start recording before the server:
   `wpr -start CPU -start Network -start Heap -filemode`
3. Run the client QA scenarios below. Stop cleanly with `quit`.
4. Stop recording: `wpr -stop target/perf/slrusted.etl "SLRusted profiling"`.
   Use `wpr -cancel` if the run must be discarded.
5. Open `wpa target/perf/slrusted.etl` and correlate CPU samples, network I/O
   and heap activity with the JSON/CSV scope rows. Use module/thread filters for
   the `slrusted.exe` process; do not attribute process-wide network traffic to a
   single scope.

ETW and the in-process spans answer different questions: ETW shows OS-level
samples and I/O, while spans show subsystem boundaries and exact retained-sample
percentiles. Neither proves client-visible equivalence.

## CLR / GC workflow (instructions only)

The managed path exists only when the experimental SLForge in-process host is
enabled. On this machine `dotnet-trace`, `dotnet-counters`, `dotnet-dump` and
PerfView were **not found**, so no CLR GC measurement was executed. If installed
locally by the owner:

```powershell
dotnet-counters monitor --process-id <slrusted-pid> --counters System.Runtime[gc-heap-size,gen-0-gc-count,gen-1-gc-count,gen-2-gc-count,allocation-rate]
dotnet-trace collect --process-id <slrusted-pid> --providers Microsoft-DotNETCoreSampleEventSource:4:5,Microsoft-Windows-DotNETRuntime:4:14 --duration 00:02:00
```

Record the SLForge plugin/module set, event count and span counts from the same
window. The Rust allocator counters must not be substituted for CLR GC counters:
they are a different heap and a different process-observable scope.

## Client QA scenarios for the owner

No client was launched by this agent. These scenarios are prepared for the owner
and remain `CLIENT_QA_REQUIRED`:

1. **Default binary.** Connect with the official client, join, forcestart, move,
   fire, open doors, call an elevator and disconnect. Expect no profiling files
   and no behaviour change.
2. **Profiling binary, no output path.** Same scenario with
   `--features profiling` but `SLRUSTED_PROFILE_OUT` unset. Expect no recording
   and no profiling files.
3. **Profiling session.** Set `SLRUSTED_PROFILE_OUT`, cap `100000`, connect two
   clients, run a round, late-join a third, restart and disconnect. Expect one
   JSON/CSV pair, `complete: true`, bounded report size and no client desync.
4. **Low cap.** Repeat with cap `1000`. Expect identical client behaviour and a
   report with `complete: false`, `dropped_samples > 0`, and percentiles labelled
   retained-only.
5. **Frame deadline.** Set `SLRUSTED_PROFILE_FRAME_DEADLINE_MS` and compare
   `deadline_misses` with trace CPU spikes. A miss is a measurement, not proof of
   a client-visible stall.
6. **Subsystem sweep.** Exercise weapons, inventory, effects, doors, elevators,
   generators and physics-heavy movement; confirm the corresponding scope names
   appear in the report with nonzero samples.
7. **SLForge boundary.** Load/reload/unload a trusted test plugin and confirm
   `plugin_dispatch` samples exist. This does not validate SLForge safety; the
   ownership/reentrancy issues from Agent 01 remain open.

## Integration conflict map

No merge, rebase, push or force push was performed. The branch is
`opt/round15-04-profiling`; work was local and uncommitted at the time of this
report.

| Other agent | Overlap | What this change did |
|---|---|---|
| 01 — SLForge safety | `slforge.rs`, `production.rs`, plugin lifecycle | Did not touch those files; only one console-dispatch span in `main.rs` |
| 02 — dirty tracking | `doors.rs`, `generators.rs`, `tesla.rs` | Added one span each to `doors.rs` and `generators.rs`; no cache or invalidation logic changed |
| 03 — replication | `sl-net`, `mirror-proto` | Added spans to `World::prepare_tick`, `Message::encode` and `Message::decode`; no dirty-state or wire logic changed |
| 05/06 — physics | `sl-physics` query and Rapier code | Added spans to six query entry points and one fixed-step site; no query semantics or parallel-mode defaults changed |
| 06 — runtime | `main.rs` | Added the report guard, frame deadline and phase spans; this is the highest-conflict file |
| All | workspace and crate `Cargo.toml`, `Cargo.lock` | Added optional `profiling` feature forwarding; review together with other feature/dependency changes |

## Verification

All commands ran through `tools/run-locked.ps1` with dedicated target directories
(`target/agent04-profiling`, `target/agent04-off`, `target/agent04-on`):

- `cargo fmt --all -- --check`: clean.
- `cargo clippy --workspace --all-targets` with `RUSTFLAGS='-D warnings'`: clean.
- `cargo clippy --workspace --all-targets --features profiling` with
  `RUSTFLAGS='-D warnings'`: clean.
- `cargo test --workspace`: all suites passed.
- `cargo test --workspace --features profiling`: all suites passed.
- `cargo check -p slrusted --all-targets --features profiling`: clean.
- `cargo test -p sl-profiling --all-targets`: 15 library tests and 6 harness
  tests passed.
- `cargo test -p sl-profiling --all-targets --features profiling`: 28 library
  tests and 6 harness tests passed.

## Explicit non-claims

- No client acceptance, speedup, tick-budget or server throughput claim is made.
- No managed/native allocation census is claimed; the allocator is an opt-in
  Rust global allocator in a dedicated profiling binary only.
- No full copy census is claimed; `count_copy` covers explicit call sites only.
- No process-wide wait measurement is claimed; the harness field is signed
  diagnostic only and the span field is per-thread.
- No ETW/WPR or CLR GC trace was collected in this round.
- No gameplay semantic change, protocol change, tick-rate change, SLForge IPC,
  global scheduler/ECS change, `Mutex<Session>` or Rapier Parallel default change
  was introduced.
