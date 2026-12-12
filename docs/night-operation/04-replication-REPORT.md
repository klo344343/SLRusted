# Night Operation — agent 04-replication

## Scope and baseline

Worktree: `D:\SLRusted-night\04-replication`, branch `night/04-replication`.
Baseline/HEAD at start: `103520a5b217072f5c304801994ccc02b63dd9d6` (Round 2.5).
Task: FPC/EntityState, transport and late join; investigate an opt-in Adaptive Spawn Budget
without changing gameplay role logic.

The lock wrapper `tools/run-locked.ps1` was inspected before any compilation: it takes
`Local\SLRustedNightBuild`, sets `CARGO_TARGET_DIR` and `CARGO_BUILD_JOBS` inside the lock and
restores them afterwards. All commands below use `-TargetDirectory D:/SLRusted-night/shared-target
-BuildJobs 2`. D had about 279 GiB free; no files were deleted and no client or public server was
started.

## Implemented changes

- `crates/mirror-proto/src/batch.rs` — `Batcher` now reuses one `NetworkWriter` for the var-uint
  length prefix instead of allocating one per `Spawn`, `EntityState` or RPC. The threshold
  calculation and byte layout are unchanged. A regression test writes messages at every var-uint
  boundary (0, 1, 239/240/241, 2287/2288, 67823/67824) and compares the complete batch with a
  fresh-writer baseline.
- `crates/sl-net/src/world.rs` — a late join reads the joining connection's player id once and
  passes the resulting `is_local_player` flag into the shared observer helper. Previously the
  `players` hash map was queried once per object in the whole 800–2000-object snapshot. Normal
  spawn still computes the flag per recipient. Differential lifecycle tests now cover both 800
  and 2000 objects with `Spawn`, `TargetRpc`, `ChangeOwner`, `SyncVar`, `Despawn` and batch order.
- `crates/litenet/src/channel.rs` — acked `ReliableMerged` packet buffers are put into a small
  per-channel free list and reused by the next merged packet instead of allocating a zeroed
  `mtu`-sized `Vec` each time. The free list is capped at `WINDOW_SIZE`, so it cannot exceed the
  number of live pending packets; byte accounting and the reliable window are untouched. Tests
  check that the reused buffer produces identical merged bytes after an ACK and that the free list
  cannot grow past the window.
- `crates/sl-game/src/session.rs` — each recipient's FPC position history is reserved for the
  target count before the first frame instead of growing incrementally. The delta contents,
  self-omission, source order and packet encoding are unchanged. A regression test checks the
  reservation with no inserted entries (a case the old path left at zero capacity).

No gameplay role logic, message id, channel, observer set, net-id allocation or dirty-bit timing
was changed. No new runtime config switch was added.

## Adaptive Spawn Budget

**Not implemented; blocker retained.** The immediate spawn path is kept. `docs/round-2/integration/
remaining-backlog.md` already records the missing contract: pending observers must differ from
active observers, late join must publish `ObjectSpawnStarted` → all initial objects in net-id order
→ `ObjectSpawnFinished` → local player, and `TargetRpc` can bypass observers on a different
channel with no cross-channel ordering. The code confirms the same constraints:
`World::spawn_observers_for_connection` inserts observers and clears dirty bits on the first
observer; `World::send_rpc` filters by observer/owner/readiness; `World::send_target_rpc` routes to
an explicit connection or owner without that filter; `World::set_owner` sends a per-recipient
`ChangeOwner`; `World::destroy` invalidates a replication slot so a stale id cannot be emitted.
Deferring publication would need a single owner-controlled object reference/lifetime model that
updates pending entries on observer changes, ownership changes, RPC route changes and scene
restart. None of that exists, so correctness cannot be guaranteed for Spawn/TargetRpc/ChangeOwner/
SyncVar/Despawn ordering. Per the task instruction, no opt-in pacing path was added and the old
path remains authoritative.

## Tests and evidence

TBD — filled after the shared build lock is released.

## Risks, blockers and next steps

- Recycled LiteNetLib buffers retain at most `WINDOW_SIZE` freed merged buffers per reliable
  channel; this is bounded memory, not a measured reduction in resident bytes.
- Batcher/FPC capacity reuse changes allocation counts only. No acceleration is claimed without an
  exclusive benchmark run.
- No official client was started; client compatibility remains unverified.
- Adaptive Spawn Budget remains blocked on the contract described above. The reproducible harness
  commands for an exclusive final run are:
  `cargo run --release -p sl-net --example replication_audit -- latejoin 2000 40`,
  `... -- grid`, and `... -- bench 950 40 100 0 40`. They were not run during concurrent agent
  activity.
- Shared README/PLAN/STATUS were intentionally not edited; proposed wording is in this report for
  the integrator.
