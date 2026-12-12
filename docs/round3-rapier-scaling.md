# Round 3 · P1d — Rapier collision scaling and memory recovery

Worktree `D:/SLRusted-night/10-rapier-scaling`, branch `optimization/round3-rapier-scaling`.
Baseline HEAD `085c91c`. Measurements use `CARGO_TARGET_DIR=D:/SLRusted-night/target-rapier`,
release, i5-11400F (6C/12T), Windows 11. Times vary with other agents' builds on the same host;
ranges below cover repeated runs.

## 1. Root cause of the contact-pair count

- HE projectile (`ItemType 25`, `HegProjectile`, asset `427210814`) has **three primitive
  colliders**: one sphere (r ≈ 0.11) and two capsules, all layer 20 `Grenade`.
- The extracted 14.2.9 matrix has `Grenade × Grenade = true` (also Default, Door, Glass, CCTV,
  Fence; Player/Hitbox/Pickup layers are excluded). Grenade-on-grenade contact is original
  behaviour, not a layer bug.
- N bodies × 3 colliders coincident in one point produce every broad-phase pair:
  `C(3N,2)` tracked pairs and `9·C(N,2)` cross-body active pairs. For N=500 that is
  **1 124 250 / 1 122 750**, exactly the audit numbers. Measured: 100 → 44 550,
  250 → 280 125, 500 → 1 122 750.

## 2. Why the first step costs tens of seconds

`physics_bench hybrid --dense-he 500 --steps 2`:

| | step 1 | step 2 |
|---|---|---|
| wall | 20.7–22.9 s | 3.0–5.6 s |
| collision | 17.7–19.7 s | 0.8–1.3 s |
| broad / narrow | 0.18–0.21 s / **17.5–19.5 s** | 0.17–0.32 s / 0.65–1.01 s |
| solver | 2.8–2.9 s | 1.6–2.6 s |
| CCD | 0 | 0 |
| per pair | ≈15.6–17.4 µs | ≈0.86 µs |

Manifold maths is cheap; the first step is dominated by building the persistent contact graph
and its allocations (edges, workspaces, solver buckets). Per-body scaling is superlinear:
100 → 279 ms, 250 → 3.25 s, 500 → ~21 s. CCD does not contribute (spawn velocity is zero in
the bench).

## 3. Retention and the cleanup fix

`Dynamics::remove` only removes bodies/colliders from the sets; Rapier drains
`ColliderSet::take_removed()` inside a pipeline pass. `advance` returns early when `items` is
empty, so a dead wave kept its graph forever:

- before the fix: 998 956 stale pairs, Rust live **5 217.8 MiB**, RSS **5 306 MiB**,
  the first `advance` did nothing (0.001 ms);
- fix: `removals_pending` marks removals; when `items` becomes empty, `NarrowPhase` and
  `PhysicsPipeline` (staged solver arenas) are replaced, the Rayon pool is re-attached for
  `rapier-parallel`, counters re-enabled. `IslandManager` is **kept** — bodies hold island
  indices that only Rapier invalidates; replacing it breaks kinematic elevator integration
  (test `grenade_detonates_before_during_after_the_shaft_change` failed by 0.64 m until the
  islands were left alone).
- after the fix: pairs **0**, Rust live **257.2 MiB**, RSS **270 MiB**. One-time cost:
  26.5 ms (100 bodies), 169 ms (250), 958 ms (500). A following wave of 100 bodies rebuilds
  44 550 pairs and steps normally (323 ms first step).

Collision-only flush was rejected: 403–1014 ms and it does not free the solver arenas.

## 4. Diagnostics and harness

- `Dynamics::contact_census` (bodies, colliders, tracked/active pairs),
  `Dynamics::step_profile` (Rapier stage timers; needs `physics-profiler`),
  `Dynamics::flush_pending_changes`.
- `physics_bench hybrid --dense-he N [--spread M] [--steps K] [--ccd 0] [--physics-mode par:N]`
  with the optional counting allocator (`--features profiling,physics-profiler`).
- Tests: releasing the graph after the last body, keeping it on partial removal, repeated
  spawn/remove waves without handle growth.

## 5. Remaining candidate (experimental, under approval)

Merging the three HE colliders into one compound collider per body removes 9× of the edges
(`124 750` for 500 bodies) and matches PhysX's actor/shape layout. It changes solver contact
ordering, so it needs trajectory/bounce/CCD/chain-detonation differential checks before it can
be considered. See the experimental commit and its section below.

## Reproduction

```sh
cargo build --release -p sl-game --example physics_bench --features profiling,physics-profiler
physics_bench.exe hybrid --dense-he 500 --steps 2
```

## 6. Experiment: compound collider for composite pickups

Status: **experimental, off by default**. `SLRUSTED_COMPOUND_PICKUPS=1` (or
`Dynamics::set_compound_pickups`) merges a prototype's mergeable parts into one collider.
Parts merge only when sensor/layer/material/groups/hooks/events/contact settings match; the
HE projectile's three parts do. Geometry, mass distribution, inertia, friction, restitution
and collision groups are preserved (`compound_preserves_mass_properties`: mass and COM within
1e-5, principal inertia within 1e-4).

### Contact pairs and first step (500 coincident HE, sequential)

| | three colliders | compound |
|---|---|---|
| colliders / bodies | 8 814 / 501 | 7 814 / 501 |
| tracked pairs | 1 122 750 | **124 750** |
| step 1 wall | 21.7–22.9 s | **3.5–4.8 s** |
| step 1 narrow | 17.5–19.5 s | **1.9–2.8 s** |
| step 1 solver | 2.8–2.9 s | 1.6–1.9 s |
| step 2 wall | 3.0–5.6 s | 1.3–1.8 s |
| live after steps | 5 258 MiB | 1 840–2 395 MiB |
| release after removal | 958 ms | 562 ms |

100 bodies: 44 550 → 4 950 pairs, 275 → 102 ms (narrow 120 → 59 ms, solver 138 → 39 ms).
250 bodies: 280 125 → 31 125 pairs, 3 246 → 643 ms.

Distributed 1 m grid (no overlaps): no regression; 500 bodies step 1 is 3.8 ms (three
colliders) vs 3.3 ms (compound); contacts are only with the floor.

### Correctness

- vertical drop with the HE material (restitution 0.6): bounce apex and resting pose within
  1 cm;
- thrown spinning slide with CCD: drift grows to **6.6 cm over 4.8 s** (same mass properties,
  different contact manifold grouping). Contact clustering is not the cause (disabling it did
  not reduce the drift); this is the reason the experiment stays opt-in;
- CCD at 60 m/s does not pass through the floor;
- doors, elevators, chain detonations and pickups still pass with
  `SLRUSTED_COMPOUND_PICKUPS=1`: `pickup_door_physics` 13, `door_physics` 13,
  `elevator_physics` 13, `grenades` 2, `grenade_chain` 1, `pickups` 3.

### Applicability

Across `data/world/colliders.json`, 29 pickup prefabs have ≥2 non-trigger colliders; 24 share
layer and material and can use the compound path (MicroHID 13 parts, SCP-330 17, armors 5,
keycards 4). Grenade pickups and SCP-2176 mix layers/materials and fall back to separate
colliders automatically.

### Parallel narrow phase

`rapier-parallel` builds do dispatch the narrow phase across the pool, but the benefit is
modest and negative in the pathological case:

| 500 HE, step 1 | sequential | par:4 |
|---|---|---|
| compound | 3.51 s (narrow 1.88 s) | 3.00 s (narrow 1.44 s) |
| three colliders | 21.7–22.9 s (narrow 17.5–19.5 s) | **40.4 s (narrow 35.9 s)** |

Parallel execution is not a substitute for reducing the pair count at this scale.

### Decision

Keep the compound representation as an opt-in experiment. The first-step gain is 4.4–4.8× and
the pair count drops exactly 9×, but the 6.6 cm sliding drift needs an owner/QA decision and a
wider trajectory differential before it can replace the three-collider representation.

Integration correction: Rapier 0.36.1 keeps persistent island links into contact state. The
first integrated version discarded the narrow phase while removed bodies were still referenced,
which reproduced an island consistency panic in both elevator grenade tests. Before replacing
contact and pipeline arenas, the integration now runs Rapier's zero-length step to process
pending removals and update island bookkeeping without advancing simulation time. The existing
`elevator_physics` grenade tests failed before this correction and pass afterwards; dynamic
cleanup tests also pass. The cleanup pass may cost more than dropping the graph directly for a
dense wave; its performance remains to be measured separately.
