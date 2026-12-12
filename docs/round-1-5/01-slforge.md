# Round 1.5 — Agent 01: SLForge safety and ownership

**Date:** 2026-11-29  
**Branch:** `opt/round15-01-slforge`  
**Status:** implemented and locally verified; local commit only, no push, merge or rebase.

This change hardens the existing experimental in-process SLForge path. It does not add a
global `Mutex<Session>`, scheduler, IPC, child `dotnet` host, ECS, second authoritative world,
or Rapier parallelism by default. Timestep, tick rate, network protocol and wire messages are
unchanged. There is no full `Session`/`World` rewrite.

## Implemented changes

### `crates/slrusted/src/slforge.rs`

- Added a process-wide runtime claim (`RUNTIME_ACTIVE`, `RUNTIME_OWNER`). A second live
  `Runtime::start` is rejected instead of replacing borrowed game-state pointers.
- Replaced raw context pointers in the managed ABI with small opaque tokens. `issue_token`
  records kind, pointer, generation and validity; `resolve_token` checks the token address and
  generation before dereferencing it. Unknown, stale, freed and wrong-kind tokens are rejected
  with status `2`. Retired tokens are kept allocated and zeroed so a stale managed pointer can
  be rejected by address rather than dereferenced.
- `ServiceContext` no longer stores a raw `Host` pointer; it holds `Option<Arc<Host>>`.
  `GameApiContext` no longer declares manual `Send`/`Sync`.
- Added owner-thread checks through `Host::check()` on game API calls and service calls/drains.
- Validated native input spans: length `0..=1 MiB`, non-null pointer for non-empty spans, non-empty
  service/method names, non-negative argument length and strict UTF-8 for names. Empty spans use
  an aligned dangling slice, never a null slice.
- Bounded managed service output to `MANAGED_OUTPUT_MAX` (1 MiB) before copying to the caller's
  buffer. `finish_service` writes `out_written` with the required size and returns status `3`
  when the caller's buffer is too small. A retry with the identical service/version/method/args
  returns the cached response instead of calling the managed service again, so a buffer retry
  cannot duplicate a mutation. A different key invalidates the cache.
- `ServiceDrain` uses the same bounded path; a retry after status `3` drains the cached event
  bytes rather than consuming events from `GameApp` a second time.
- Object handles compare against `World::lifecycle_epoch()`. Player handles combine that epoch
  with a per-connection disconnect counter and cross-check `World::player(conn)` against
  `Players::get(conn)`, covering disconnect/reconnect and same-ID recreation.
- `Runtime` now owns optional `GameApp`, service, game API and host slots. `shutdown()` is
  idempotent: it clears the game API, invalidates tokens, stops the managed host and drops all
  contexts. `Drop` calls the same path. Failed start/reload cleanup releases the runtime claim.
- `slforge reload|unload <id>` now validates the module ID (non-empty, one token, at most 128
  characters) before passing it to the managed host.

### `crates/slforge-inprocess/src/production.rs`

- Replaced the single global reentrancy flag with `MAX_CALL_DEPTH = 8` and a RAII
  `CallbackGuard` that decrements the depth on normal return, error and managed exception.
- Every managed entry point (command, player, connection, `ConnectionOpening`, `BeforeDamage`,
  service call and `set_game_api`) enters through `enter_callback()`, which enforces owner thread,
  active host and depth limit.
- `game_state_allowed()` now permits game-state FFI only while a managed callback is active on
  the owner thread. The old `BeforeDamage`-only flag is gone; sequential event dispatch is kept.
- `shutdown()` rejects a wrong-thread call and is a no-op on an already inactive host.

### `crates/sl-net/src/world.rs`

- Added `lifecycle_epoch: u64` with `lifecycle_epoch()`. It is bumped on every successful
  `destroy()` and on `clear_scene()`, so destroyed/recreated objects with the same net ID get a
  new handle generation immediately.

### `crates/slforge-inprocess/src/lib.rs`

- Made the CLR negative fixture independent of test ordering: it now supplies a valid nethost
  path with a missing assembly. The previous "missing nethost" assertion passed only if that
  test ran before another fixture initialized the process-wide CLR host.

### `tools/smoke/slforge-server-smoke.ps1`

- Updated the bot invocation to the current CLI:
  `join --data <data> --server 127.0.0.1:<port> --seconds <n>`.

## Resolved rejection reasons

| Rejection reason | Resolution |
|---|---|
| Overlapping mutable server reference during event dispatch | Owner-thread callback entry, bounded depth, no mutable game graph stored in managed contexts; dispatch remains synchronous and sequential. |
| Repeated `Runtime::start` | Single process-wide claim; a second live start is rejected and logged. |
| Unsound raw-pointer service interface | Opaque token registry validates address/kind/generation before dereference; service context owns `Arc<Host>`. |
| Empty/invalid input | Null, length, empty-name and UTF-8 checks before any service mutation. |
| Managed output-bounds bypass | Intermediate 1 MiB buffer, explicit `out_written` and cached retry for status `3`. |
| Leaked context retaining a large graph | Idempotent shutdown drops `GameApp`, service, game API and host slots and invalidates all tokens. |
| Late object-handle invalidation | `World::lifecycle_epoch()` bumps on `destroy` and `clear_scene`; handles compare the epoch. |
| Unchecked reentrancy | Depth-limited callback guard with `Drop` cleanup on all managed entry paths. |

## Verification

All heavy builds used `tools/run-locked.ps1` with the dedicated Cargo target
`C:\Users\Finor\AppData\Local\Temp\opencode\slrusted-target-round15-01` and `-BuildJobs 4`.
No builds or tests were run in parallel against the same target directory.

| Check | Result |
|---|---|
| `cargo fmt --all` followed by `cargo fmt --all -- --check` | PASS |
| `cargo clippy --workspace --all-targets -- -D warnings` | PASS, no warnings |
| `cargo test -p slrusted --bin slrusted` | PASS, 4 tests (token rejection, input spans, cached response, plugin path) |
| `cargo test -p sl-net` | PASS, 12 unit + 2 loopback + 5 rate + 1 doc test; includes `identity_removal_bumps_lifecycle_epoch` |
| `cargo test -p slforge-inprocess -- --nocapture` with explicit CLR fixture env | PASS, 5 tests |
| `cargo build --release -p slrusted -p sl-bot` | PASS |
| Embedded-CLR server smoke | PASS, exit code 0, no child `dotnet.exe` |

CLR fixture environment (paths only; no secrets):

```powershell
$env:SLFORGE_NETHOST = 'C:\Program Files\dotnet\packs\Microsoft.NETCore.App.Host.win-x64\8.0.25\runtimes\win-x64\native\nethost.dll'
$env:SLFORGE_INPROCESS_DIR = 'D:\SLRusted-round15\01-slforge\slforge\SLForge.InProcess\bin\Release\net8.0'
$env:SLFORGE_INPROCESS_PLUGIN = 'D:\SLRusted-round15\01-slforge\target\slforge-inprocess-fixture\fixture'
$env:SLFORGE_TEST_LOG = 'D:\SLRusted-round15\01-slforge\target\slforge-inprocess-fixture\lifecycle.log'
```

The real CLR fixture executed `added:7`, `joined:7`, three `BeforeDamage` cases, `leaving:7`,
owner-thread rejection, reload, unload, re-load and shutdown. Its log contains three `enabled`
and three `disabled` lines. The duplicate-plugin and NaN-damage exception traces printed during
the run are the fixture's expected negative cases.

The smoke run used the embedded CLR, a loopback port, a locally built `sl-bot`, and the local
data directory `D:\SLRusted-new-main\data` because this worktree has no `data/`. Its plugin log
shows `enabled`, `added:1`, `joined:1`, `disabled`, `enabled`, `disabled`, `enabled`,
`leaving:1`, `disabled`. Report:
`C:\Users\Finor\AppData\Local\Temp\slforge-smoke-86565ee6-b47f-488a-809b-92d90788848a\report.json`.
The game client was not launched.

## Honest gaps

- No real game-client QA; client-visible desync or plugin UX was not checked.
- The end-to-end stale-handle reconnect fixture (`-ExpectedStaleHandles`) was not run. Stale
  behavior is covered by Rust unit tests and world epoch tests, not a full bot reconnect scenario.
- Service lifecycle/version/dependency contracts remain incomplete. The generic binary ABI still
  uses intermediate buffers and copies; game-state access is minimal and restricted to a
  synchronous callback on the owner thread; there is no enforced callback timeout.
- Linux runtime, EXILED/LabAPI compatibility and performance benchmarks remain untested. No
  performance numbers are claimed.
- Retired token records are intentionally retained for address-based stale rejection (bounded to
  `MAX_TOKENS` per runtime lifetime); their memory overhead was not measured.
- No extractor was changed, so `data/world` does not need regeneration.
