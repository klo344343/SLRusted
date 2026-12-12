# Development roadmap — preliminary dependencies and acceptance

This roadmap is intentionally incomplete until `gameplay-coverage-matrix.md` is
expanded against 14.2.9. Priorities identify work, not a claim that the inventory is complete.

| Priority | Task and dependencies | Completion criterion |
| --- | --- | --- |
| P0 | Implement SCP-939 mimicry and ripple sources in `scp939.rs`, voice/session paths after tracing native recording, filtering and lifetime. | Native differential cases and owner-led client playback/visibility pass; cleanup and privacy are covered. |
| P0 | Complete SCP-3114 `IInventoryRole` restrictions in inventory and role dispatch. | Each native inventory operation has positive/negative role tests and client scenarios. |
| P1 | Resolve Pocket exits/item return and elevator/LCZ presentation using matched reference and Rust traces. | Native trigger/replication evidence and paired client recordings cover normal, late-join and restart transitions. |
| P2 | Inventory every role, item, ability, facility object and protocol hook against 14.2.9; resolve stale README/STATUS claims. | Each row cites native method, Rust path, test or explicit missing case, dependencies and client requirement. |
| P3 | Classify HE, flash and SCP-018 trajectory errors across game logic, collider geometry, transforms, lifecycle, replication and PhysX/Rapier contacts. | Controlled independent fixtures isolate each cause; no global solver trial is accepted without broad regression evidence. |
| P4 | Exercise reconnect, map replacement, object/handle cleanup and memory lifecycle after correctness fixes. | Repeated lifecycle tests and a separately planned soak show no stale state or unbounded growth. |
| P5 | Measure a full 100-real-player round at 120 TPS; investigate 255 separately. | Reproducible acknowledged delivery, actual work, deadline tails, CPU, queues and memory recovery meet owner-defined thresholds. Synthetic bot numbers alone do not qualify. |
| P6 | Extend SLForge Game API/events only after relevant gameplay contracts stabilize; then design SDK and LabAPI/EXILED adapters against real plugins. | Lifecycle, ordering, cancellation, stale handles and compatibility are tested end to end; unsupported APIs are explicit. |

Before Stage 2, establish stable gameplay operations and event boundaries, owner-thread
access rules, versioned handles and safe unload semantics. Existing Stage 1 infrastructure
does not imply LabAPI or EXILED compatibility.

## Work packages and order

### A — missing mechanics

1. Trace SCP-939's recording source, privacy, buffer ownership, playback and ripple
   recipients in the 14.2.9 assembly; implement through `scp939.rs`,
   `session/scp939.rs` and `voice.rs`. Finish only after cancellation, death, role
   change and disconnect cleanup plus actual-client recording and playback pass.
2. Audit `IInventoryRole` decisions for SCP-3114 in pickup/search, equip, drop,
   disarm and death. Implement missing restrictions in the existing centralized
   paths; verify each native allow/deny case and ownership lifecycle.
3. Inventory effect activation sources (`PitDeath`, SCP-1344 observer, sinkhole)
   against target assembly and map assets. Only implement sources present in 14.2.9;
   validate geometry and role/visibility changes with isolated scenarios.

### B — partial gameplay

1. Pocket exit and item lifecycle: `session/scp106.rs`, `session/pocket_dimension.rs`,
   `pocket_exit.rs`; compare capture, trigger selection, return placement and cleanup.
2. Audit each SCP-079 camera, AP, lockdown, generator, recontainment and facility path
   against native classes. Record state/RPC sequence and client camera/HUD results.
3. Extract any missing authored SCP-244 fog/animation data, wire it into existing
   extractor/runtime and regenerate local files; compare doors, fog and exposure.
4. Build per-firearm cases from animator transitions, attachment state and native
   callbacks; check draw, reload, chamber, drop, re-equip and late join. Exercise the
   shared logic before adding weapon-specific code.
5. Reconcile seasonal SCP-330, SCP-021-J and thrown-item fields and target holiday
   gates against schema and prefab extraction; separately identify unsupported modes.

### C — physics compatibility

Use the existing native traces and Rust replay to compare object geometry, local/world
transforms, module handoff, sleep/wake and transmitted motion first. Split genuine
game-logic errors from solver/contact differences and fixture omissions. Add paired
fixtures for moving cabins and dynamic actors before changing contact behavior. Retain
the measured HE 0.676 m, flash 1.282 m and post-switch SCP-018 12.54 m as results for
their specific captures, not universal thresholds. Rejected speculative CCD and spin
cap trials stay rejected unless broader evidence changes the decision.

### D — network and graphical client

Use `mirror-proto`, `sl-net`, replay and `sl-bot` to compare byte order, target RPC
recipients, object references, initial spawn, late join, disconnect/reconnect and
replacement scenes. Then the owner runs the paired 14.2.9 client checklist for
doors/elevators, LCZ gas/audio, abilities, weapons, item use and animations. Server
tests or one bot join do not close rendering, prediction or audio observations.

### E — stability

After the above, add bounded multi-round lifecycle tests for object/serial state,
plugin handles, timers, scheduled worker results, connection churn and retained
memory. Run a separately planned soak with measurement of peak and post-load recovery;
the existing short scenario is only a smoke test.

### F — performance

Keep sequential default and preserve experimental profiles. Reproduce the accepted
Round 4.5 scenarios with identical work and acknowledged deliveries, then measure
120 TPS with 100 real players using owner/network/worker CPU, p95/p99, deadlines,
queue lengths and memory. Treat 255 TPS as a separate feasibility target. Do not
sum isolated synthetic speedups or treat bots as human-client acceptance.

### G — SLForge Stage 2

Start with stable gameplay contracts from A/B and actual event order. Extend entity
handles, owner-thread Game API, lifecycle and cancellation with Rust and managed
integration fixtures. Completion requires deterministic event ordering, mutation and
cancel semantics, unload/reload and stale-handle coverage.

### H — plugin compatibility

After the Stage 2 API contracts exist, inventory LabAPI/EXILED surface and dependencies
using representative plugins. Implement and test supported adapters incrementally;
document unsupported Unity/Harmony capabilities and required plugin changes. The
embedded host and minimal SDK do not establish source or binary compatibility.
