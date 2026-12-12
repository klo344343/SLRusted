# Round 2 — Agent 10: deep critical audit

**Date:** 2026-11-29\
**Branch:** `arch/round2-10-slforge`\
**Base:** `8543b9b3852277b30321ed0a0b20803c8413e80c`\
**Implementation under audit:** `d4425ad3fdf85bf76bdaf066176c8c03ca7fc9da`\
**Implementation commits:** `4b52ce40ed5986d4825c1a75c136035c89d473b9`, `451de934081279b29962218f749b747f6a6d78ee`\
**Audit fix commit:** `fc33fe6` (subject: `Harden SLForge audit findings`)\
**Local verification:** all targeted checks pass; working tree clean; no push, merge or rebase.\
**Final status:** `NOT_READY_FOR_INTEGRATION` because of unresolved cross-agent architecture blockers.

This is a critical re-audit of the Round 2 SLForge work. It separates proven local defects from
intentional design limits, fixes the proven defects in this branch and records the remaining
integration contracts. No official game client was launched. No `data/` file or extractor was
changed, so `data/world` does not need regeneration.

## Overall verdict

- **Memory safety / ownership:** no proven violation was found. Game pointers stay inside the
  owner-thread `GameApiContext`; managed code receives opaque tokens and short-lived UTF-8 spans,
  never Rust references or game objects. Wrong-thread, wrong-phase, stale-token and reentrant paths
  are rejected.
- **Local correctness:** 13 confirmed defects were fixed with regressions. All targeted Rust, CLR
  and formatting checks pass after the fixes.
- **Architecture integration:** still blocked. Four agents use incompatible resource identities;
  plugin epochs are not composed with authoritative world/object/player epochs; no Worker Pool
  adapter or Scheduler cost bridge exists; Agent 01 reports `NOT_READY_FOR_INTEGRATION`.
- **Production scope unchanged:** no production worker pool, no Native Patching, no second world,
  no global `Mutex<Session>`, no CLR-thread game mutation, no IPC/child host, no fake
  Unity/EXILED/LabAPI shim and no async mutable event.

## Confirmed defects fixed in this audit

| # | Defect | Fix and regression |
|---:|---|---|
| 1 | `CostRegistry::record_rejection` used `+= 1`: debug panic inside FFI or release wraparound. | Saturating increment. Covered by `cost::tests::aggregates_are_bounded_and_dropped_records_are_visible`. |
| 2 | `take_snapshot()` restored `dropped_records`, so an old loss was reported forever. | `std::mem::take` clears the counter at each drain boundary. Regression: `take_snapshot_clears_dropped_record_accounting`. |
| 3 | No way to remove retired plugin cost aggregates. | Added `CostRegistry::discard_plugin`, asserted in the same regression. |
| 4 | `Host::shutdown` cleared the cost sink/token before `stop()`; a failed stop left `active = true` with a dead sink. | `stop()` now runs first; sink release, token release and subscription invalidation happen only after success. |
| 5 | `Runtime::shutdown` released tokens and the process-wide runtime claim even when the managed host refused to stop. | Pointers are hidden immediately, but tokens, contexts and the runtime claim survive a failed stop so a retry can succeed. |
| 6 | `Host::shutdown` had no callback-depth guard. | Rejects shutdown during a callback; regression proves the cost sink survives the failed attempt. |
| 7 | Event subscriptions kept invoking a stopped `Host` held by another `Arc`. | Stopping drops the subscription lifetime token; regression asserts zero dispatches after `shutdown()` while the `Arc` is still alive. |
| 8 | Rust and managed plugin ID rules differed (whitespace/path separators accepted by the manifest loader). | Shared native shape; `is_valid_plugin_id` is used by both sides. Real-CLR fixture rejects `{"id":"a b",...}`. |
| 9 | A later managed plugin that threw or wrote an invalid value discarded earlier valid mutations in the same event. | `ConnectionOpening`/`Damage` native values are staged per dispatch and committed only after the loop; damage is range/finite checked per plugin. `CorruptFixture` writes `NaN` through reflection and the earlier `5.0` mutation still wins. |
| 10 | An expired scoped EventBus handler could still be invoked if its owner died during the same dispatch. | Per-handler check before invocation; `dispatch` now returns the number actually invoked. Regression: `scoped_handler_expiring_during_dispatch_is_not_invoked`. |
| 11 | `ResourceGate::set_phase` could move between dispatch phases while a permit was alive. | Added `PhaseError` and active-permit accounting. Regression: `gate_refuses_phase_change_while_a_permit_is_active`. |
| 12 | `CommandQueue` bounded entry count but not total payload bytes; stale submissions were accepted and silently dropped later. | Added `max_queue_bytes`, `owned_bytes()`, `CommandError::Stale`, `CommandDrain { ready, stale }` and epoch-checked submit/drain. |
| 13 | Background planning and completion accepted retired plugin epochs and had no total byte bound. | `plan`/`complete` now require a current epoch; added byte accounting, `discard_epoch` and a stale-reload regression. |
| 14 | Native patch declarations had no patch kind; two replacements on the same target could be registered. | Added `PatchKind` and deterministic replacement conflict detection. No hook is installed. |
| 15 | Parallel `slrusted` tests raced on the process-wide runtime claim. | `TEST_RUNTIME_LOCK` serializes the two tests that mutate it. |

## Explicit recheck of the three earlier defects

| Test | Result | Notes |
|---|---|---|
| `gate_rejects_conflicting_nested_borrows_and_restores_after_drop` | PASS | Nested read/write conflicts are rejected and dropping a permit restores the prior state. The new phase guard covers the previously unchecked transition around that state. |
| `command_queue_is_bounded_ordered_and_discards_retired_epochs` | PASS | Strengthened with total byte accounting, explicit stale outcomes, sequence preservation after rejection and a real epoch reload. |
| `sink_token_rejects_invalid_bytes_and_stale_tokens` | PASS | Opaque tokens, invalid UTF-8/length and stale sink IDs are still rejected at the native boundary. |

## Audit areas and verdicts

### 1. FFI ownership, pointer provenance and reentrancy — PASS with fixes

Source pointers originate only from `GameApiContext::set`, which is called by an owner console
command. Every Game API FFI callback requests an `AccessPermit` before dereferencing a pointer and
is wrapped in `catch_unwind`; managed exports catch `Exception`. `Host::enter_callback` bounds
nesting at 8, and game-state FFI is allowed only at depth 1. Managed code receives `usize` sink
tokens, plain integers and stack structs borrowed for one synchronous call. No proven aliasing,
null/length/alignment, foreign-thread or stale-pointer violation remains. Shutdown ordering and
depth checks were hardened as listed above.

### 2. Game API phase and declaration accuracy — PASS with fixes

`GameApiContext::set` now rejects a non-`Dispatch` phase and returns `Result`; `clear()` hides all
pointers before attempting the phase transition, so a stray permit cannot expose live state. The
owner-command-only declarations are asserted exactly:

- read: `Session`, `World`, `Players`, `MirrorServer`;
- write: `World`, `Players`; write-set: `Session`, `MirrorServer`.

A layout test asserts that Rust `GameApi` is exactly one pointer plus six function pointers,
matching `SLForge.SDK.GameApiNative` on the current x64 target. Game API remains unavailable inside
all seven events; there is no new CLR-to-game path.

### 3. Resource gate — PASS

`ResourceGate` remains `Rc`-backed and therefore `!Send`/`!Sync`. Permits prove only an owner-thread
phase/borrow window and hold no game reference. Nested conflicting borrows fail, permits restore on
drop, and phase changes are rejected while any permit is active. This is still owner-thread
gating, not a parallel execution mechanism.

### 4. Resource commands and commit queue — PASS with fixes

Commands are owned values with declared reads/writes and `world_epoch`; no pointer or live borrow is
queued. Submission now validates the plugin epoch, total bytes and per-payload limits; commit occurs
only in `DispatchPhase::Commit`. Ready and stale results are returned separately, so nothing is
silently discarded. This module is still inert: the integrator must apply commands on the owner
thread and validate authoritative epochs there.

### 5. Background work staging — PASS with declarations only

`BackgroundTask`, `BackgroundResult`, `BackgroundTaskSink` and `BackgroundResults` define a future
adapter contract. Planning and completion now reject retired plugin epochs; completion adds no more
than the configured pending/byte limits; `discard_epoch` releases staged bytes. Results drain only
at `Commit`. No worker is started and no task is submitted in production.

### 6. Plugin lifecycle and identity — PASS with fixes

`PluginEpochs` rejects reload/unload while a callback is in flight and marks old generations stale.
The shared `is_valid_plugin_id` rule is now used by native console commands, epoch registration and
the managed manifest loader: one non-empty UTF-8 token of at most 128 bytes, no whitespace, control
characters or path separators, and not `.`/`..`. The real-CLR fixture verifies both native and
managed rejection paths.

### 7. Cost attribution and snapshots — PASS with fixes

The sink still uses an opaque token; invalid bytes, bad lengths and stale/released tokens are
rejected. Counters saturate, drains clear both aggregates and dropped-record accounting, and
`discard_plugin` prevents retired IDs from reporting old measurements. Attribution uses managed
`Stopwatch` wall-clock elapsed time, not CPU time. `SetCallCostSink` remains additive: an old
ABI-2 assembly starts successfully but reports no costs.

### 8. Synchronous EventBus semantics — PASS as documented, one defect fixed

- Rust handlers run in priority order (higher first, stable registration order for ties) over one
  shared `&mut E`; later handlers see earlier mutations and cancellation, but cancellation does not
  stop iteration.
- Managed handlers have no priorities; `Ids` is sorted by manifest ID with ordinal comparison.
- A managed plugin exception is caught per plugin, logged and does not escape through the ABI.
- `BeforeDamage` and `ConnectionOpening` are cancellable; all seven events are synchronous.
  Events: `ConnectionOpening`, `ConnectionOpened`, `ConnectionClosed`, `PlayerAdded`,
  `PlayerJoined`, `PlayerLeaving`, `BeforeDamage`.
- A scoped handler whose owner dies during dispatch is now skipped and excluded from the returned
  invoked count.
- Pure Rust dispatch with no subscribers remains allocation-free. After `attach`, each dispatch
  still crosses into CLR; there is no managed fast path.
- Rust handler panic propagation is an intentional trusted-Rust API limit, not a new regression.

### 9. Managed event mutation and validation — PASS with fixes

Native event structs are staged locally in `PluginManager`. Each plugin receives fresh SDK args
built from the current staged value; only a successful, range-valid result is written back to the
stage, and the stage is committed to native memory after the loop. `CorruptFixture` bypasses the
SDK setter with reflection and writes `NaN`; the host discards only that mutation and preserves the
earlier `5.0`. `ConnectionOpening` cannot be uncancelled because the SDK exposes only cancellation.
The native side still rejects a final non-finite/out-of-range damage before touching the Rust event.

### 10. Shutdown, failed stop and restart — PASS with fixes

`Host::shutdown` rejects foreign threads and reentrant calls, calls managed `stop()` first, and only
on success releases the cost sink/token and drops the subscription lifetime token. `Runtime::shutdown`
is idempotent after success; on failure it keeps tokens, contexts and the runtime claim so a retry
can clean up, while hiding game pointers immediately. Real-CLR tests cover failed nested shutdown,
post-shutdown dispatch suppression, clean restart and repeated runtime restart. Managed assembly
unload is **not** proven; the CLR is process-wide and only the managed host is stopped/restarted.

### 11. Native Patching declarations — PASS as declaration only

`PatchDeclaration` now carries `PatchKind::{Prefix, Postfix, Replacement, Finalizer}`. The registry
orders activation by `(order, id)`, validates epochs and rejects resource conflicts; two
replacements on the same target conflict. No IL/native hook is installed and no game code or data is
modified. Full Native Patching remains out of scope.

### 12. Cross-agent architecture alignment — BLOCKED

Observed agent SHAs and identity models:

| Agent | SHA | Identity model |
|---|---|---|
| 10 SLForge | `fc33fe6` (audit fix; contracts from `d4425ad`) | `enum ResourceId` (8 values), `ResourceSet`, `TaskId(u64)`, `PluginEpoch { slot, generation }` |
| 01 Resources | `ffa5db0` | `ResourceGroup` + stable `u32` ids, `WorkEpoch { world_id, generation, plan_revision, player_epoch, object_epoch, input_epoch }` |
| 02 Dependencies | `eb570f0` | `ResourceId(u32)`, `SystemId(u32)`, `AccessScope`/`OwnerScope`/`OwnerToken` |
| 03 Worker Pool | `43c0491` | symbolic `ResourceId(u64)`, `TaskId`, `GroupId`, `TaskSpec` |
| 04 Scheduler | `9e1c945` | `SubsystemId`, `TaskKind`, scheduler `TaskId`, `Completion`, `CostModel` |
| 05 Multi-Rate | `38eb2f5` | timing `SystemId`/`TimerId` |
| 06 Physics Queries | `f8e3c4e` | `BatchStamp { world_id, revision }` and owner generations |
| 07 Replication | `f594b5c58cc9f53ed54b7f1fd485d1be52210c3e` | slot/visibility invalidation and state executors |
| 08 Gameplay | `41f0323` | `GameplayResource`, `SystemId`, 47 `SystemSpec`s |

Blockers, in priority order:

1. **No canonical `ResourceId`.** Four incompatible types exist. SLForge's eight-value enum cannot
   be treated as canonical. A lossless mapping is required to 01 `ResourceGroup`/concrete owners,
   stable 02 `ResourceId(u32)` declarations and symbolic 03 `ResourceId(u64)` metadata.
   `Config`, `PluginRegistry`, `PatchRegistry` and `GameApp` have no direct 01 group equivalent and
   need explicit owners.
2. **Epoch composition is incomplete.** `PluginEpoch` covers load/unload/reload only. Before a
   deferred result is applied, it must also carry/validate authoritative `world_id`, generation,
   plan revision and, where relevant, player/object/input epochs, following 01 `WorkEpoch`, 06
   `BatchStamp` and 07 invalidation semantics. Round restart request vs. completed restart must be
   respected.
3. **`BackgroundTaskSink` is not wired to the common Worker Pool.** An integrator adapter must map
   `BackgroundTask` to 03 `TaskSpec`, enforce dependencies/conflicts/budget/cancel outside the pool,
   post completions to the owner thread and commit only after full epoch validation. 03 does not
   guarantee commit order equals completion order.
4. **Scheduler cost bridge is missing.** SLForge snapshots are per-plugin wall-clock aggregates;
   04 consumes stable `SubsystemId`/`TaskKind` completions and a cost model with `cpu_duration`.
   A bounded, deterministic bridge must be added. Raw plugin names, pointers and game references
   must not cross it.
5. **Access-control models are separate.** 02 `AccessScope`/`OwnerToken` is dependency-graph
   accounting; SLForge `ResourceGate`/`AccessPermit` is a runtime owner-thread window. Both may
   coexist, but need one shared identity mapping and a written integration rule.
6. **Agent 01 is not integration-ready.** Its audit at `ffa5db0` states
   `NOT_READY_FOR_INTEGRATION`; `SessionViews` covers only 27 of 173 direct `Session` fields.
   SLForge declarations must remain owner-thread-only until narrow borrow-safe projections exist.

### 13. Scope, invariants and verification — PASS locally

Preserved: one authoritative `Session`/`World`; no `Mutex<Session>`; no second world; no raw-pointer
bypass; no `Rc<RefCell>` across threads; no CLR-thread mutation; no production worker pool; no
child .NET host or IPC; no UB; no fake engine shims; ABI version 2 unchanged. `BeforeDamage` remains
synchronous, may mutate/cancel damage on the owner thread, and is never deferred. Game API is
available only during `DispatchPhase::OwnerCommand`.

## Real checks and results

All commands ran on Windows x64 through `tools/run-locked.ps1`, with dedicated
`CARGO_TARGET_DIR=C:\Users\Finor\AppData\Local\Temp\opencode\slrusted-target-round2-10` and
`CARGO_BUILD_JOBS=2`. No game client was launched. The audit used targeted checks only; no full
workspace test, comparative benchmark or release build was added to this change.

| Check | Result |
|---|---|
| `cargo fmt --all` and `cargo fmt --all -- --check` | PASS |
| `cargo clippy -p slrusted -p sl-plugin-api -p slforge-inprocess --all-targets -- -D warnings` | PASS, no warnings |
| `dotnet build slforge/SLForge.InProcess/SLForge.InProcess.csproj -c Release --nologo` | PASS, 0 warnings, 0 errors |
| `dotnet build slforge/tests/FixturePlugin/FixturePlugin.csproj -c Release --nologo` | PASS, 0 warnings, 0 errors |
| `cargo test -p slforge-inprocess --lib` with real CLR fixture | 22 passed, 0 failed |
| `cargo test -p sl-plugin-api --lib` | 7 passed, 0 failed |
| `cargo test -p slrusted --bin slrusted slforge` with real CLR fixture | 11 passed, 0 failed |
| `git diff --check` | PASS |

The real-CLR run used the official .NET 8 `nethost.dll`, the built `SLForge.InProcess` host, the
generated `FixturePlugin` manifest, `SLFORGE_TEST_LOG`, `SLFORGE_TEST_THREAD=1` and
`SLFORGE_TEST_EVENT_GAME_API=1`. It exercised duplicate/invalid load rejection, staged mutation,
corrupt-plugin isolation, cancellation, owner event order, foreign-thread service/Game API
rejection, event-time Game API rejection, cost attribution, shutdown during callback, post-shutdown
dispatch suppression, host restart and repeated runtime restart.

## Remaining limits — do not claim otherwise

- Managed assembly unload is not proven; only host stop/restart is tested.
- No memory-leak proof, CPU-time attribution, Linux run, performance benchmark or client acceptance
  exists for this audit.
- Game API is not restored in events. Any future event-side Game API access must follow a completed
  Resource Architecture; the old unsafe implementation must not return.
- Native Patching, production worker threads and async mutable events are not implemented.
- Old ABI-2 managed assemblies without `SetCallCostSink` still start, but `slforge costs` is empty.
- Rust handler panic propagation, managed ordering by plugin ID and the absence of a managed
  no-subscriber fast path are documented design limits, not defects fixed here.
- The generic managed ABI still uses bounded intermediate buffers/copies; a full service
  lifecycle/version/dependency contract remains future work.

## Final integration status

The local branch is clean and all targeted checks pass. Integration cannot be declared ready while
the canonical resource identity, composed authoritative epochs, Worker Pool adapter, Scheduler cost
bridge and Agent 01 resource projections remain unresolved by the other Round 2 agents.

NOT_READY_FOR_INTEGRATION
