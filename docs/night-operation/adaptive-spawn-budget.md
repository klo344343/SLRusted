# Adaptive Spawn Budget

The server currently publishes the initial scene synchronously. `World::spawn_observers_for_connection`
visits existing objects in net-id order between `ObjectSpawnStarted` and `ObjectSpawnFinished`.
The local player is added after that sequence. RPCs sent via `World::send_target_rpc` can bypass
observer membership and select a delivery channel independently of Spawn.

## Publication contract

- Track each connection by its scene epoch and connection generation. Track each deferred object
  reference by its net id and the generation of its world slot. Keep pending peers outside
  active observer sets and exclude them from broadcast delta reads and dirty-bit bookkeeping.
- Admit a pending entry against estimated bytes and object count before queuing it. At publication,
  validate both generations and serialize the *current* owner, transform and initial component
  states. Charge actual bytes before changing the entry to active. Use the same reliable-ordered
  connection channel for Spawn and any replayable publication that refers to the new net id.
- Preserve late-join Started, ascending initial object ids, Finished and the local-player spawn
  order. Use an explicit barrier at Finished. Client-ready publication, local ownership and
  connection-specific follow-up work must run only at that boundary. Prep time for a snapshot
  can be paced without changing the existing commit boundary, but the reliable burst remains.
- A pending object can absorb ordinary SyncVar and ownership changes into its initial snapshot.
  Preserve observer-specific dirty state for already active peers. After Spawn, enqueue ChangeOwner
  and deltas through the same ordered publisher. Drop a destroyed pending object and its queued
  references. Send Despawn only for active observers. On disconnect or scene restart, invalidate
  pending entries and their reserved bytes before admitting work for a reused connection id.
- Retain a TargetRpc only if its declared prerequisites, delivery channel and scene semantics
  allow it to be replayed. Some RPC payloads reference a second identity. Track those references
  too. Never change a channel to invent an ordering guarantee. The transport ACK is not evidence
  that Unity has applied a Spawn from another channel.

## Admission and overflow

Allocate a byte allowance per network poll from an owner-managed rate controller with per-peer
fairness. Allowance can shrink when the previous send exceeded its time target or reliable bytes
approach a configured watermark. Far-future jobs receive no reservations. Cap deferred bytes,
records, object references and join age independently per connection and globally. At exhaustion,
apply the existing bounded-queue policy or fall back before the connection has emitted a partial
late-join transaction. Pausing a partially published transaction indefinitely risks leaving client
state inconsistent. Measure live reliable bytes separately from pending bytes and from the
transmit copies already materialized by Mirror.

## Readiness for implementation

A publisher needs a complete direct-message and TargetRpc inventory with delivery channels,
object dependencies and explicit replay semantics. An unclassified message must hold pacing
disabled. Required tests cover late-join wire order, pure setup versus mutable snapshots, queued
SyncVars, owner changes before and after Spawn, destroy/reuse, disconnect/reconnect, scene restart,
slow receivers, aggregate overflow and cross-channel loss or delay. The library can prove ordered
enqueue on a single channel. Cross-channel application order requires evidence from the client
protocol. Immediate publication remains the server path.
