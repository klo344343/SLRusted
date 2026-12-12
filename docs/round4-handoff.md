# Round 4 handoff

This is a planning handoff, not authorization to implement Round 4. Start from the final integration commit and record its hash in each agent's report. Keep the official client closed; the owner handles client acceptance. Sequential execution and separate pickup colliders remain the defaults. Do not revive rejected P1b candidates or change simulation rates or protocol without a separately reviewed decision. Use private extracted data only locally; do not commit it, keys, or game-derived material.

## Shared contracts and coordination

The game thread owns authoritative `Session`, `World`, transport, and commit order. `TickRuntime` offers bounded scoped work with sequential fallback; work must not escape its scope or mutate shared gameplay state. `GameplayPreparation` and `sl-physics::QueryView` support existing read-only query preparation; validate revisions and preserve deterministic ordered commits. `World::prepare_tick` prepares slots and packed replication, while `MirrorServer` and `NetDriver::pump` handle batching and transport. Physics dynamic state belongs to `Dynamics`; projectile flyby still uses exact `ray_capsule` after a conservative filter. Inventory owns serial state across drops and transfers.

Four independent branches may investigate in parallel, but any change to a shared contract requires a written proposal, baseline tests and explicit integration after the affected owners review it. File boundaries below are exclusive implementation ownership, not restrictions on reading. No agent edits another agent's files, root `Cargo.toml`/`Cargo.lock`, README, PLAN, shared config, or this handoff without integration coordination. Add dependencies and shared API changes only through a separately coordinated integration commit. Each agent records source/base, exact commands, data availability, results and unresolved risks; measurements must be isolated and comparable.

## 1. Runtime and CPU budget

Own `crates/sl-runtime/`, `crates/sl-profiling/`, and runtime-specific tooling. Investigate aggregate tick budget, pool utilization, scheduling overhead, contention and workload-dependent sequential fallback; retain bounded queues and scoped lifetimes. Coordinate runtime API proposals with gameplay and network before editing shared call sites. Do not edit gameplay, physics, replication or transport files. Read `docs/round-2/integration/architecture.md` and the Round 3 gameplay report.

## 2. Gameplay, motor, hitbox, spatial queries

Own `crates/sl-game/` gameplay, movement, hitbox and query orchestration, excluding projectile and inventory files assigned below. Inspect the teleport grounding and generation checks, Dummy join, motor and hitbox costs, and ordered spatial-query results. Preserve gameplay semantics and revalidate mutable state before commit. Client teleport acceptance remains open: `docs/round3-teleport-qa.md`. Propose query API changes to simulation owner; do not edit `sl-physics`, networking, projectile or inventory modules.

## 3. Simulation, Rapier, projectiles

Own `crates/sl-physics/` and `crates/sl-game/src/session/scp_throwables.rs`, `grenade_actions.rs`, `crates/sl-game/src/grenades/` for coordinated projectile work. Review contact-state cleanup under repeated waves and real data. Compound pickups are experimental opt-in (`SLRUSTED_COMPOUND_PICKUPS=1`); trajectory differences remain unresolved. Preserve the existing conservative SCP-018 filter, exact ray test, event order and scratch reuse. Coordinate any common `Session` changes with gameplay owner. See `docs/round3-rapier-scaling.md` and `docs/round3-p1a-projectiles.md`.

## 4. Network, parallel replication, bounded buffers

Own `crates/sl-net/`, `crates/mirror-proto/`, `crates/litenet/` and their network tests. Preserve wire bytes, per-recipient ordering, scene cleanup and disconnect lifecycle. Existing reliable transport limits do not establish end-to-end bounds for Mirror batchers and transmits; investigate admission, fairness, slow peers, memory recovery and loss. Any asynchronous snapshot must address generation/revision validation and ordered authoritative commit. Existing scoped parallel packing and fallback require differential checks. See `docs/round35-network-optimization.md` and `docs/round-2/07-replication-audit.md`. Network hardening is a separate scope and must not be started without authorization.

## Cross-round open work

- Inventory serial state can survive final pickup destruction. The proposal in `docs/round3-p1c-inventory.md` changes several call paths and needs a separate lifecycle investigation and regression tests; never destroy state on drop, pickup or transfer. Assign implementation explicitly before editing inventory/pickup files.
- `guard_shoots_class_d` is a known random-sensitive flaky test; distinguish it from new failures and retain the test.
- Official-client acceptance, sustained network backpressure and isolated performance acceptance remain open. Synthetic tests do not establish client compatibility or production readiness.
- Preserve known gameplay gaps documented in README and PLAN. Resolve cross-owner file changes sequentially at integration, not in overlapping agent branches.
