# Round 2 — Agent 10: SLForge multicore/resource-safety preparation

**Date:** 2026-11-29\
**Branch:** `arch/round2-10-slforge`\
**Base:** `8543b9b3852277b30321ed0a0b20803c8413e80c`\
**Status:** implemented and locally verified; local commits only, no push, merge or rebase.\
**Final implementation commit:** `451de934081279b29962218f749b747f6a6d78ee`

This change prepares the experimental embedded-CLR plugin path for the Round 2 multicore and
resource-safety architecture without enabling experimental multithreading in production. There is
still one authoritative game world, owned by Rust. No `Mutex<Session>`, second world, raw-pointer
bypass, `Rc<RefCell>` across threads, CLR worker mutating game state, child .NET host, IPC bridge,
UB or Native Patching implementation was introduced. Tick rate, network protocol and wire messages
are unchanged. Plugins still default to the owner thread; `BeforeDamage` remains a synchronous
event that can modify or cancel damage, not a deferred command.

## Implementation commits

| SHA | Subject |
|---|---|
| `4b52ce40ed5986d4825c1a75c136035c89d473b9` | Add declarative SLForge resource and cost contracts |
| `451de934081279b29962218f749b747f6a6d78ee` | Gate SLForge game API with owner-command permits |

A later documentation-only commit updates this report, `README.md` and `PLAN.md`; it is not an
implementation commit.

## Implemented changes

### `crates/slforge-inprocess/src/resources.rs` (new)

An inert declaration module. It starts no workers, owns no game state and performs no FFI. It gives
the resource, dependency, scheduling and worker-pool agents one typed vocabulary:

- `ResourceId`, `ResourceSet`, `DispatchPhase` and `AccessDeclaration` describe what a callback,
  patch or background task reads/writes and in which phase.
- `ResourceGate` is `Rc`-backed and therefore `!Send`/`!Sync`. It issues RAII `AccessPermit`s only
  on the owner thread, only in the declared phase, and only when no conflicting nested borrow is
  active. Dropping a permit restores the borrow state.
- `PlayerSnapshot`, `GameSnapshot` and `CommandLimits` define bounded owned observation data.
  Health is validated before a snapshot can reach managed code.
- `PluginEpoch` and `PluginEpochs` track load/unload/reload generations, reject reload or unload
  while a callback is in flight, and mark old epochs stale.
- `ResourceCommand` is a typed, owned mutation proposal (`SetPlayerHealth`, `EmitServiceEvent`)
  with validation and declared reads/writes. `CommandQueue` is owner-affine, bounded, sequenced and
  drains only in `DispatchPhase::Commit`; stale epochs can be discarded before commit.
- `PatchDeclaration`, `PatchRegistry` and `ActivationBoundary` declare deterministic `(order, id)`
  activation points and reject conflicting resource declarations. No code or game data is patched.
- `BackgroundTask`, `BackgroundResult`, `BackgroundTaskSink`, `BackgroundResults` and
  `BackgroundLimits` define a contract for a future common worker pool. Completed results are
  staged in bounded owner-thread buffers, drained only at commit and filtered by current epoch.

### `crates/slforge-inprocess/src/cost.rs` (new)

- `CostRegistry` stores bounded per-plugin/per-operation aggregates (`MAX_NAME = 128`,
  `MAX_KEYS = 512`), saturating counters and an explicit dropped-record count.
- `issue_sink`/`release_sink` expose an opaque token instead of a Rust data pointer. The native
  `record_cost` sink validates spans and UTF-8 and is safe to call from the synchronous managed
  callback. `MAX_SINKS = 8`.
- `CostSnapshot` and `take_snapshot` let an integrator feed a future scheduler without exposing
  game state.

### `crates/slforge-inprocess/src/production.rs`

- `Host` optionally resolves `SetCallCostSink`. The managed ABI stays at version **2**; the export
  is additive, so an older ABI-2 assembly starts successfully but reports no costs.
- The sink is installed after a successful `start()` and cleared on failed setup, shutdown and
  host drop. A zero context installs a no-op sink before the token is released.
- `cost_snapshot()`/`take_cost_snapshot()` expose aggregates. The real-CLR fixture now asserts
  attribution for `player_added`, `player_joined`, `before_damage` and `player_leaving`, verifies
  event order, and conditionally asserts foreign-thread rejection and event Game API rejection.

### `slforge/SLForge.InProcess/EntryPoint.cs` and `PluginManager.cs`

- `EntryPoint.SetCallCostSink` is an optional `[UnmanagedCallersOnly]` export. `StopHost` clears
  the sink before disposing the manager.
- `PluginManager` measures connection, player, `BeforeDamage` and ABI service loops with
  `Stopwatch` in `finally` blocks, so an exception still produces attribution. The managed side
  passes short-lived UTF-8 spans through a function pointer and never receives a Rust object.
  Sink setup is rejected during a callback.

### `crates/slrusted/src/slforge.rs`

- `GameApiContext` owns a `ResourceGate`. It starts in `DispatchPhase::Dispatch` and switches to
  `DispatchPhase::OwnerCommand` only while an owner console command publishes live game pointers;
  `clear()` returns it to `Dispatch`.
- All six Game API FFI functions (`player_info`, `player_get_health`, `player_set_health`,
  `object_exists`, `player_handle`, `object_handle`) request a permit before dereferencing any
  game pointer. Reads and writes use named `AccessDeclaration`s; wrong thread, wrong phase or a
  conflicting nested borrow returns status `1`.
- A regression test asserts the Game API declarations are owner-command-only, that dispatch
  denies them, that a write conflicts with an active read, and that releasing the permit restores
  write access.
- `Runtime::take_cost_snapshot()` and the console command `slforge costs` expose cost aggregates
  for diagnostics. No game state is exposed by this path.

### `crates/slforge-inprocess/src/lib.rs`

- Exposes the new `cost` and `resources` modules next to `production`.

## Architecture and preserved invariants

- One authoritative `Session`/`World` remains in Rust; no state is copied into a plugin runtime.
- `ResourceGate`, `CommandQueue` and `BackgroundResults` are owner-affine. They cannot be sent to
  a CLR worker or captured by a spawned task.
- A permit is only proof of an access window. It holds no `Session`, `World`, raw pointer or
  `RefCell`; the integrator still holds the Rust borrow at each call site.
- `Decision` and `Dispatch` phases have no Game API access. `BeforeDamage` stays synchronous and
  limited to event mutation/cancel.
- Owner-only operations remain confined to `DispatchPhase::OwnerCommand`.
- Deferred results are validated, bounded, epoch-filtered and applied in sequence on the owner
  thread during `Commit`.
- Native Patching is reduced to declaration points. It does not patch code or game data.
- Background work is a contract only. SLForge does not start a worker pool or runtime.
- Reload/unload/load, stale handles, shutdown and restart behaviour from Round 1.5 are preserved.

## Public interfaces

**Rust (`slforge_inprocess::resources`):** `ResourceId`, `ResourceSet`, `DispatchPhase`,
`AccessDeclaration`, `ResourceGate`, `AccessPermit`, `PlayerSnapshot`, `GameSnapshot`,
`CommandLimits`, `PluginEpoch`, `PluginEpochs`, `ResourceCommand`, `CommandError`, `QueuedCommand`,
`CommandQueue`, `ActivationBoundary`, `PatchDeclaration`, `PatchError`, `PatchRegistry`, `TaskId`,
`BackgroundError`, `BackgroundLimits`, `BackgroundTask`, `BackgroundResult`,
`BackgroundTaskSink`, `BackgroundResults`.

**Rust (`slforge_inprocess::cost`):** `CostRegistry`, `CostSnapshot`, `issue_sink`, `release_sink`,
`record_cost`, `take_snapshot`.

**Rust (`slforge_inprocess::production`):** `Host::cost_snapshot`, `Host::take_cost_snapshot`,
`CostSinkFn`.

**Rust (`slrusted::slforge`):** `Runtime::take_cost_snapshot`, console command `slforge costs`.

**Managed:** `EntryPoint.SetCallCostSink` (optional additive export, ABI version 2 unchanged).

## Integrator actions

The contracts are not production functionality yet. To adopt them safely:

1. Set `ResourceGate` phases at each dispatch boundary and request permits at authoritative
   resource call sites. Keep event dispatch in `Decision`/`Dispatch` with no Game API window.
2. Call `PluginEpochs::enter`/`leave` around managed callbacks. Reject unload/reload while in
   flight and discard queued commands from retired epochs.
3. Route owned `ResourceCommand`s through `CommandQueue` and apply `drain_for_commit(Commit)` in
   sequence on the owner thread after validating `world_epoch` and handles.
4. Implement `BackgroundTaskSink` once on the common worker pool. Call `BackgroundResults::complete`
   from its owner-thread completion callback and drain only at `Commit`. Never invoke a CLR
   callback or pass a live game reference to a worker.
5. Honour `PatchRegistry::activate` at declared boundaries, respecting `(order, id)` and conflict
   rejection, before any future patch implementation is added.
6. Feed `CostSnapshot` into scheduling decisions if/when adaptive scheduling is enabled; use
   `slforge costs` for operator diagnostics.

No extractor was changed, so `data/world` does not need regeneration.

## Real checks and results

All commands ran on Windows x64 with a separate `CARGO_TARGET_DIR`
(`C:\Users\Finor\AppData\Local\Temp\opencode\slrusted-target-round2-10`) and `CARGO_BUILD_JOBS=2`.
No game client was launched.

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` | PASS |
| `cargo clippy --workspace --all-targets -- -D warnings` | PASS, no warnings |
| `dotnet build slforge/SLForge.InProcess/SLForge.InProcess.csproj -c Release --nologo` | PASS, 0 warnings, 0 errors |
| `dotnet build slforge/tests/FixturePlugin/FixturePlugin.csproj -c Release --nologo` | PASS, 0 warnings, 0 errors |
| `cargo test -p slforge-inprocess --lib` with the real CLR fixture | 16 passed, 0 failed |
| `cargo test --workspace` with the real CLR fixture | PASS, all suites |
| `cargo build --release -p slrusted` | PASS |
| `release/slrusted.exe --help` | PASS |

The CLR fixture used the official nethost DLL from the installed .NET 8 hosting pack,
`SLFORGE_INPROCESS_DIR` pointing at the built managed host, `SLFORGE_INPROCESS_PLUGIN` pointing at
a generated fixture manifest, `SLFORGE_TEST_LOG`, `SLFORGE_TEST_THREAD=1` and
`SLFORGE_TEST_EVENT_GAME_API=1`. The fixture exercised:

- duplicate load rejection, unload, reload and clean shutdown/restart;
- owner-thread event order (`added` → `joined` → `leaving`) and four enabled/disabled cycles;
- `BeforeDamage` mutation, cancel and invalid-float rejection;
- foreign-thread service and Game API rejection (`service-thread-rejected`, `game-thread-rejected`);
- Game API unavailability inside player events (`event-game-api-unavailable`);
- cost attribution for all four measured event operations;
- opaque-sink rejection of invalid bytes and stale tokens.

The first full workspace run exposed three test-only assertion mistakes: a nested read permit was
temporary, a bounded queue was still full when a stale command was submitted, and a rejection row
was assumed to be the first sorted snapshot entry. These were corrected before the final run; no
production behaviour changed as a result.

## Known limits and risks

- The resource, command, patch and background modules are declarations, not an active scheduler.
  No worker pool, Native Patching implementation or production multithreading is enabled.
- `BackgroundTaskSink` must be implemented by the integrator on the common runtime; until then
  no background work is submitted.
- Per-plugin cost attribution requires the new managed export. An old ABI-2 assembly still starts
  but produces an empty `slforge costs` result.
- The generic binary ABI still uses intermediate buffers/copies; service lifecycle/version/dependency
  contracts remain incomplete.
- Linux runtime and real performance benchmarks are still untested. Client acceptance was not
  performed in this round.
- The managed sink callback borrows UTF-8 spans for one synchronous call; the native side validates
  them and the managed side keeps them alive in `fixed` blocks. This contract must be preserved by
  any future managed change.
- EXILED/LabAPI compatibility still requires a separate audit against read-only sources.
