# Round 2 runtime architecture

The server owns one `Session`, one Mirror `World` and one authoritative collision world. The
legacy network send and gameplay call sites decide when they need output. Startup configuration
`[runtime]` enables a common preparation runtime in `slrusted/src/tick_runtime.rs`. The default
`sequential` mode uses the existing direct paths. The worker-assisted paths are experimental.

## Ownership and execution

1. **Prepare.** The owner creates disjoint packed-state jobs from the current Mirror tick plan.
   The SCP-1853 effect prepares up to 128 linecasts for one observer after applying the original
   camera, range, floor and fog tests. These jobs borrow geometry and contain no mutable game state.
2. **Order and readiness.** One graph declares the SLForge owner command phase, state packing,
   publication, line-of-sight preparation and the effect commit. Stable resource IDs come from
   `ResourceGroup`. One wall-domain `Timeline` accepts explicit requests from the legacy call
   sites. Event readiness can neither move simulation time nor synthesize a send tick.
3. **Admission.** One scheduler admits opportunistic offload in each phase. Its quota applies to one
   persistent pool. The owner charges the sum of worker wall time against the shared CPU admission
   window when per-thread CPU time is unavailable. The same work runs immediately on the owner if
   parallel admission is denied or the queue is full. Offload denial cannot skip a gameplay action.
4. **Execute.** Each accepted chunk borrows a disjoint slice and immutable input. The pool has
   bounded job count and estimated bytes. The waiter joins the scope before it reads any result.
   No worker holds a `Session`, Mirror server or CLR callback. Scope lifetime depends on draining
   all accepted closures through normal return, caller unwind and shutdown. The integration fixes
   completion publication, atomic wait edges, inline worker identity and shutdown.
5. **Validate and commit.** Mirror validates exact packed-job completion and rebuilds authoritative
   bytes if the executor fails. The exclusive tick-plan borrow keeps lifecycle changes out of the
   scope. The stamped query batch checks query coverage, world identity and geometry revision. The
   owner also verifies the actor incarnation and every target's ID/incarnation in original order.
   All effects, observer selection and emission remain on the owner in the original call order.

There is no asynchronous completion queue in these paths. Disconnect, restart, object removal and
plugin unload occur outside scoped work. A manual restart request invalidates the Session planning
epoch. The next world inherits the lifecycle ledger and receives its own world identity.

SLForge commands use the owner graph scope and the existing phase/permit gate. The graph
conservatively expands a coarse Session write to the game resource groups. World and Mirror
map to Network, Players maps to Player, and services and registry map to Runtime. Managed ABI 2,
event mutation and synchronous BeforeDamage keep their original ordering. Plugin continuation,
patching and background declaration types have no production worker dispatch or commit path.

## Adaptive Physics isolation

The audited source is `05f96679e3616d42a0716c31396d450c03b77d09`. It detects moving kinematic
bodies instead of treating every kinematic body as a perpetual Stable constraint, accounts for
rate-gate carryover and reports clamped time. It is held outside the candidate. In a
`rapier-parallel` build its `PhysicsPool::new(Sequential)` starts with no attached pool. The
new adaptive path refuses that state, while the existing `Session::update_pickup_dynamics`
calls legacy `advance`. Importing it unchanged would let that path inherit the caller's Rayon
pool. The shared bridge also reserves long-lived worker loops independently of live quotas.
The candidate uses the existing steady cadence. The baseline experimental Rapier feature uses
its own bounded executor and is covered only as an isolated feature combination.

## Transport

LiteNetLib counts original queued and in-flight reliable packet bytes, with packet and fragment
headers, until ACK, supersession or disconnect. Each message is admitted as a whole before
fragment allocation. The defaults are 8 MiB per peer and 64 MiB globally. Overflow closes the
affected peer and increments the dedicated counter. Existing transmit datagram limits continue to
bound transient copies. The reliable byte gauge describes charged packet bytes and excludes
allocator overhead, receive state and separately measured copies.

The global guard rejects the current peer when its message would exceed the host budget. The
per-peer limit restrains a single slow receiver. Global admission fairness and optional traffic
prioritization have yet to be evaluated under simultaneous pressure.

## Runtime Monitor contract

| Signal | Source and units |
| --- | --- |
| Target rate | `network.tickrate`, Hz; legacy idle behavior remains separate. |
| Frame and gameplay wall time | `sl_metrics` Frame and GameTick duration histograms. Counters are cumulative and percentile estimates come from histogram buckets. Measured throughput needs a monotonic sampling interval. |
| Workers | `RuntimeHandle::stats`, current active/parked/total, active budget, queue depth/estimated bytes, cumulative jobs and wall nanoseconds. |
| Scheduler | Last `Decision` with quota, health/pressure, remaining budget, admission/deferral and diagnostics. Frame wall over target is the pressure input. Complete deadline and true CPU instrumentation remain open. |
| Replication | Owner report logs cumulative packing wall time and parallel/fallback batches. Mirror exposes batcher and transmit buffer gauges and the world exposes packed cache bytes. |
| Transport | Prometheus cumulative sent/received datagrams and bytes, reliable queue overflows, separate current reliable packet and transmit queue byte gauges. |
| Physics | Existing current collision-instance gauge; stable step path. Step/backend rate, active/sleeping bodies and backlog need the audited adaptive physics input. |
| Plugins | SLForge bounded plugin/operation wall-time aggregates via `slforge costs`. The scheduler consumes total frame pressure and does not treat CLR wall aggregates as worker CPU completions. |
| Memory | Process resident bytes gauge. |
| Spawn pacing | Immediate publication. There is no pending-spawn queue or pacing gauge. |

The Monitor may aggregate snapshots off the hot path. Worker running time and plugin elapsed
time are wall measurements. Gauges are instantaneous, and counters/histograms are cumulative.
