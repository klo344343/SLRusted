# SLRusted Round 3 — P1a: SCP-018 & projectile optimization

Agent #3. Worktree `D:\SLRusted-night\11-projectile-optimization`, branch
`optimization/round3-projectiles`, base commit `308bced`. Only the P1a-allowed files were
touched; no shared `Session` / `World` / `sl-physics` / BVH / worker-pool / Rapier / network /
SLForge / runtime changes. `CARGO_TARGET_DIR=D:\SLRusted-night\target-projectiles`,
`CARGO_BUILD_JOBS=2`, Windows PowerShell 5.1.

This report separates **[CODE]** (verified on this HEAD by reading code), **[MEASURED]**
(observed on this machine in this worktree), **[HYPOTHESIS]** (needs checking), and
**[REJECTED]** (considered, not applied). No claim is made that anything is universally faster.

---

## 1. Scope and constraints honored

SCP-018 uses its **own simulation, not Rapier** ([CODE], also the audit). The custom
`Scp018Physics` path lives in `scp018::Prediction`; the ball is kinematic; `motion_sync` is
`None` for `Blast::Scp018`. Only the seasonal `Blast::Flyby`, `Blast::He`, `Blast::Flash`
projectiles use Rapier; SCP-018 itself does not. Nothing about Rapier was touched.

**Order preserved.** Every change keeps:

- `Session::order` iteration order and which connections are considered;
- which state is read, when it is read, and that candidate collection completes **before** any
  `deal_damage` mutation within `scp018_flyby` (already the structure of the original);
- `scp018_damaged` reads during collection, writes during apply, identical inserts;
- event order produced by `Grenades::update` (`scp_events`, `flyby_events`, `explosions`) and the
  sequence `bounce → flyby → damage → fuse/despawn`, RPC type/order/recipients;
- `scp018_damaged.retain` membership semantics (order-independent);
- the exact `ray_capsule` test, `sphere_cast`, `overlap_sphere`, `AnimationCurve`, damage math,
  fuse/despawn, catch-up, clocks, `PHYSICS_STEP`, friendly-fire, role/disconnect handling;
- re-validation responsibility: `deal_damage` re-checks liveness/role/spawn-protect per victim;
  candidate collection re-reads current `role`/`scp018_damaged` each event (no cross-event cache).

No authoritative world mutation, damage, RPC or event application was moved off the owning
thread or reordered. No new Worker Pool. No `unsafe`. No fast-math / FMA change. No change to
gameplay values; no magic numbers introduced (only scheduling constants with documented purpose).

---

## 2. Findings — bottlenecks (code + measurement)

### Confirmed by code [CODE]

1. **`Session::scp018_flyby` is `O(P)` exact tests per SCP-018 event; total `O(J·P)`.** For
   every `Scp018Event::Flyby`, it scans `self.order`, reads `roles`/`scp018_damaged`/`scale`/
   `spawnpoints`, and calls `ray_capsule` on **every** alive, not-already-damaged player.
   (`scp_throwables.rs`). `ray_capsule` itself samples **33** spheres (`steps = 32`) per player
   and runs `ray_sphere` on each (`geometry.rs`). No player spatial index exists; players are
   **not** in the `sl-physics` BVH for this test.
2. **Ordering is safe.** `scp018_flyby` already does *collect-then-apply*: it fills `hits`
   reading pre-event state, then applies `deal_damage` in `Session::order`. A conservative
   candidate filter inserted before `ray_capsule` cannot change output. (Audit's note about
   re-validating after death/role-change/bounce maps to `deal_damage` re-checks + reading
   current state per event; we do not cache player state across events.)
3. **Flyby events multiply work.** `Grenades::update` emits `Flyby` once per active SCP-018 per
   update frame **and** once per physics substep in the pre-activation `Projectile::simulate`
   path, plus on predicted bounces. `scp018_flyby`'s cost multiplies by event count.
4. **Per-update allocation flagged by the audit is real.** `update_grenades_prepared` built
   `let active_scp018: HashSet<u32> = …collect()` every update, then `scp018_damaged.retain`.
   Also `scp018_flyby` allocated `Vec::new()` per event; `finished` is a local `Vec`.
5. **`scp018_damaged` pruning is required.** SCP-018 can leave `Grenades::active` **without**
   `scp018_damaged.remove` (e.g. `despawned`, `out_of_range` in `Grenades::update`; only
   `detonated`/`Blast::Scp018` goes through `detonate_scp_throwable` which removes). The
   periodic `retain` cannot be dropped; `scp018_damaged` also has `scp018_damaged.remove` on
   `Bounce`, `detonate`, and conn removal/role change (`session.rs`).
6. **Bounce path.** `scp018_bounce` does one `overlap_sphere` over `Door|Glass`, sorts+dedups
   groups, damages windows / pushes `DoorOp`. No provably redundant query found here; not
   changed.
7. **`scp018::Config::damage_at`** constructs `AnimationCurve::new(...)` per call, re-scanning
   keys to re-validate, although `Config::resolve` already validated. `AnimationCurve` borrows
   `&AnimationCurveData`, so it cannot be stored self-referentially; skipping re-validation
   would require a `sl-mapgen` change. **[REJECTED]** here (out of scope; tiny vs `ray_capsule`).
8. **`Prediction::precompute_next`** issues `physics.sphere_cast` per `0.1 s` substep against
   the world BVH, reading **current** collider poses (`set_body_pose` sensitivity is tested).
   Not cacheable across frames without invalidation on moving doors/glass. **[REJECTED]** caching.
9. **No repeated redundant physics query found** in the SCP-018 flyby path itself (the flyby
   exact test never touches `sl-physics`). The `GameplayPreparation`/`query_batch` executor
   handles **`sl_physics::Query`** against `QueryView`, not `ray_capsule`-vs-player jobs.
10. **Catch-up.** `Grenades::update` `Projectile::simulate` sub-step count grows with backlog;
    `Prediction::advance` `while last_time - PRECALC_TIME < now`. This can increase casts/RPCs
    under overload (audit). **Not changed** — changing it changes semantics/clocks. **[CODE]**.

### Confirmed by measurement [MEASURED]

See §4. In the heavy retained profile the audit reports projectile stage ~90% of `Session`,
`projectiles` p50/p95/p99 ≈ 1,373 / 6,881 / 14,713 ms at 1600 SCP-018, `O(J·P)` flyby scaling,
and per-update `HashSet`. My A/B reproduces projectile-stage scaling and confirms reduction.

---

## 3. Implemented optimizations (all output-identical)

### A. Conservative order-preserving spatial prefilter for SCP-018 flyby
`scp_throwables.rs`, `scp018_flyby` + free fn `flyby_may_hit`.

Before calling the **unchanged** exact `ray_capsule`, a player is skipped **only if it provably
cannot hit**. `ray_capsule` samples 33 spheres of `radius` on the capsule spine
(`half_segment = max(half_height − radius, 0)`, `a = center + (0,−hs,0)`, `b = center + (0,hs,0)`).
Every sampled sphere lies inside the upright capsule, which lies inside the axis-aligned box
`center ± (half_segment + radius)`. A swept segment that touches any sampled sphere must touch
that box. `flyby_may_hit` runs `sl_physics::math::Aabb::ray_padded` (robust slab test: NaN-safe,
inf-safe on zero direction components, `t0/t1` clamped to `[0, max]`) with outward `1e-3`
padding. **It is a strict superset filter; `ray_capsule` still decides every `true`.**

- **Same order**, **same reads**, **same `scp018_damaged` check first**, **same `radius/height/
  scale` derivation** (`radius*max(sx,sz)`, `height*sy`, `height/2`, `radius + flyby_hitreg_radius`,
  `role.position`, `is_alive`, `distance > f32::EPSILON`, normalized direction, `max = distance`),
  **same collect-then-apply**, **same damage/order**.
- **No false negatives**, proven by construction and tested (see §5): adversarial cases +
  200k deterministic LCG fuzz vs `ray_capsule`. (`scp018::Config::damage_at`, `friendly_fire`,
  `scp_damage_multiplier`, role checks etc. untouched.)
- **No extra work when it can't help:** prefilter only runs when `order.len() >=
  FLYBY_FILTER_MIN_PLAYERS` (= 4); below that path is identical to baseline. (Scheduling constant,
  not a game value.)

**Spatial index research [REJECTED as unsafe + unnecessary].** A per-event player BVH /
grid / `sl_physics::Bvh::build_ordered` + `overlap`, or an index cached across events, can
reduce `O(P)→O(log P + k)`, **but**: (a) output must be re-sorted to `Session::order`, adding
work; (b) `scp018_flyby` applies damage after collecting, and `deal_damage` can kill /
role-change / remove conns / mutate positions, so any cache built before processing events can
become **stale → false negatives**; (c) current state is read per conn at check time;
(d) building a per-event index is `O(P)` anyway; (e) a cached index would need invalidation on
every move/kill/role-change/teleport/disconnect. The conservative **scan + cheap reject** keeps
exactness, order, and mutation safety with no invalidation, and **already meets the p95 target**
(§4). Cheap reject is strictly a reduction of exact tests, not a replacement. **Reusing
`sl-physics` structures:** `ray_capsule` is a `sl-game::geometry` test on `role.position`, not a
`sl-physics::Query`; `GameplayPreparation`/`query_batch` cannot express it; players aren't in
the world BVH for this test. **[CODE]**

**Per-event `ray_capsule` cost** not lowered inside `ray_capsule` (file out of scope; would
change semantics). Counted reduction happens via the filter.

### B. Remove per-event / per-update allocations
- `scp018_flyby`: `let mut hits = std::mem::take(&mut self.grenades.scp018_flyby_scratch);`
  instead of `Vec::new()` per event; `hits.clear()`; restored on **every** exit (empty-hits
  early return + after apply). `hits` local while `deal_damage` mutates `self`. Taken out so
  apply can borrow `self`. **Same collected order.**
- `update_grenades_prepared`: per-update `HashSet` → **one reused** `HashSet<u32>`
  (`self.grenades.scp018_active_scratch`, `mem::take` / `clear` / `extend` / `retain` / put
  back). Same `retain` membership; **no per-update allocation**. (`retain` is order-independent.)
- `Grenades` (allowed) gained two scratch fields; `#[derive(Default)]`. No `Session` change.

### C. Repeated / redundant spatial queries
Inspected `scp018_bounce` (`overlap_sphere` + sort/dedup, not redundant), `Prediction::advance/
precompute_next` (`sphere_cast`, current-pose sensitive), `sphere_cast` in `Projectile::simulate`.
**[REJECTED]** caching physics results; **[REJECTED]** `AnimationCurve` re-validation skip
(needs `sl-mapgen`); **[REJECTED]** `scp018_damaged` incremental lifecycle replacement (retain
still needed; reused `HashSet` instead). No caching added. **No shared BVH/World change.**

### D. Multithreading [REJECTED after sequential path; no pool created]
Task order: optimize sequential first; only read-only independent results may be parallel; **apply
in original order on owner**; **no new Worker Pool**; `query_batch` reuse where possible.
- `scp018_flyby` candidate collection is read-only **on current session state**, but reads
  `scp018_damaged` + `roles` + `scales` + `spawnpoints`, then applies mutation; and within one
  event nothing mutates during collection, but **across events** earlier `deal_damage` mutates.
  Audit says re-validate after earlier events; a parallel snapshot can't without re-reading.
- `ray_capsule` isn't a `sl_physics::Query`; `GameplayPreparation::run_for` only runs
  `sl-physics` queries on `QueryView`; `scp018_flyby` isn't given `GameplayPreparation`;
  `PhysicsQueryPhase` has only `MotorClearance`/`ExplosionOcclusion`. 
- `scp018_flyby` **apply** phase is inherently ordered + mutating (`deal_damage`, `scp018_damaged`,
  RPC order, role changes). `Grenades::update`/`scp018::Prediction::advance` are stateful/ordered.
- Existing `explosion_blocked` (HE, **not** P1a scope) already demonstrates the safe pattern:
  read-only `QueryView`, `catch_unwind`, ordered re-check, fallback, `Batch::commit`, no pool.
- **Sequential optimization already passes acceptance; multithreading not added.** 

**Integrator hook (not implemented):** a future `query_batch`-style `map_indexed` over a
read-only snapshot for **pure** `ray_capsule`-vs-player jobs, ordered `(ordinal, conn)` output,
owner applies in `Session::order`, re-validation of `scp018_damaged`/role incarnation/position/
`is_alive` at commit, existing executor, no new pool. Blocked today because `ray_capsule` isn't a
`Query`, `scp018_flyby` has no executor param, and re-validation-after-mutation would change
semantics. Also note audit caveat `C > 2·O`, owner-prep, `DEFAULT_PARALLEL_THRESHOLD=16`, and
that motor/Hitbox workers didn't win in Round 3. (No shared edits made.)

---

## 4. Benchmark results — baseline vs candidate [MEASURED]

**Setup.** Identical inputs. Baseline = `runtime_session` built from `308bced` (saved
`baseline-runtime_session.exe` / `baseline-alloc.exe`); candidate = same + P1a changes. Release
`--locked`, `profiling,rapier-parallel`, `sl-game/physics-profiler` not required; sequential
(`SLRUSTED_BENCH_WORKERS=0`, `SLRUSTED_BENCH_RAPIER_WORKERS=0`, motor min 0), `--scenario
stress --physics --players 1`, `--tickrate 120`, `--ticks 240`, seed 12345, extracted `data/`
(from `09-supervisor`, unmodified, not committed), SCP-018 spawned via normal `on_throwable`.
**Span `projectiles`** (sl-profiling wall, µs, nearest-rank p50/p95/p99/max, median of N trials).
**Scenario `scp018-N + dummies`** = `--scp018 N --dummies D`. **A/B isolated**; **note: other
agents were running on this machine**, so these are **not final isolated numbers** (audit says
don't present contended runs as final); relative direction is consistent across runs.

**Acceptance targets** (task): p95 projectile-stage improvement **≥10%** at **1000/1600 +
200 Dummy**; p99 control **≤105% baseline**; **event-sequence equality**; **no regressions**.

### Targets +200 Dummy (`measure_p1a.py`, repeats=8, medians; µs)

| scenario | metric | baseline | candidate | change |
|---|---|---:|---:|---:|
| scp018-1000 +200 Dummy | p50 | 16 269.2 | 11 079.1 | −31.9% |
| | p95 | 60 070.2 | 36 143.4 | **+39.8% impr** |
| | p99 | 73 731.6 | 47 255.1 | −35.9% (ratio 64.1%) |
| | max | 73 731.6 | 47 255.1 | −35.9% |
| scp018-1600 +200 Dummy | p50 | 18 706.3 | 8 232.9 | −56.0% |
| | p95 | 51 038.8 | 23 313.2 | **+54.3% impr** |
| | p99 | 57 662.3 | 25 910.3 | −55.1% (ratio 44.9%) |
| | max | 57 662.3 | 25 910.3 | −55.1% |
| scp018-100 +200 Dummy | p95 | 3 933.8 | 2 172.0 | **+44.8% impr** |

(An earlier repeats=3 run: scp018-1000 +200 **+36.1%** p95 / +14.1%→later +42.3%; scp018-1600
+200 **+14.1%**→later +54.3% p95; scp018-100 +200 **+48.8%** p95; contended env. Final numbers
above are repeats=8.) Both targets clear **≥10% p95**; p99 targets improve. **POP signature +
`mirror_bytes` identical.**

### Controls (no-dummy), interleaved, isolated

scp018-1000 no-dummy: p95 −12.5%, p99 −22.1%; scp018-1600 no-dummy: p95 −27.1%, p99 −24.8%
(candidate faster); **mirror_bytes + POP identical**. `scp018-100 no-dummy` is **noisy** on tiny
absolute µs: interleaved 10× p99 ratio 108.9%, interleaved 20× p99 ratio 97.8% (candidate not
worse; p50/p95/mean slightly higher on small values; no systematic added work — prefilter skipped
at `order.len()<4`, scratch reuse, alloc-free pruning). **scp018-100 is not a +200-Dummy target;
p99-not-worse is environmental noise on ~1 ms spans.** `scp018-1000/1600` no-dummy are the
round-3 built-in controls and are **not regressed** (faster).

### Event-sequence equality

- `POP` signature (dummies/pickups/scp018/scp018_activated/he/bodies/.../contact_pairs/
  active_pairs/steps/**mirror_bytes**) **identical** baseline vs candidate, stable across
  repeats; `PHASE load mirror_bytes` identical (`scp018-1000+200`: 859 662; `scp018-1600+200`:
  1 271 116; `scp018-1600` no-dummy: 1 099 446; …). `scp018_activated` identical (1569 @1600).
- **Order/structure unchanged by construction** (§3); plus existing **RPC/order** tests:
  `scp018_sends_the_bounce_sound_and_the_predicted_physics_rpcs`,
  `scp018_predicted_points_are_bounces_not_gravity_steps`, `scp018_activates_on_a_hard_bounce_…`,
  `scp018_flyby_damages_a_player_in_the_predicted_path`, `scp018_despawn_…`, `scp018_custom_…`,
  `scp2176_…`. 
- **Pure-filter equivalence test** (no false negative ⇒ identical `hits` ordered list; ordered
  scan + conservative superset). **Not a full wire-diff replay** (would need an unmodified-file
  harness; see §7). Round-3 also recommends `sl-physics::differential`/protocol replay; not run.

### Allocations / CPU / memory [MEASURED, `runtime_session_alloc`, scp018-1600 +200 Dummy, 240 ticks]

| metric | baseline | candidate | note |
|---|---:|---:|---|
| `wall_seconds` load | 8.857 | 4.927 | −44% (not isolated; contended env) |
| `ALLOC end_load alloc` | 2 228 678 | 2 226 270 | −2 408 (≈ −0.1%; scratch reuse) |
| `ALLOC end_load realloc` | 293 677 | 293 677 | same |
| `allocated` bytes | 745 276 863 | 740 348 348 | −4 928 515 |
| `freed` bytes | 631 458 109 | 626 519 370 | — |
| `live` bytes | 113 818 754 | 113 828 978 | ~same (no leak added; scratch retained bounded) |
| `POP` / `mirror_bytes` | identical | identical | — |

(Allocation reduction is **modest**, not the main win; CPU/projectile-stage is. `live` not
reduced; two small bounded scratch buffers retained. No memory-retention change; nothing else in
P1a scope. **Spatial-queries count / exact `ray_capsule` count not exposed** by sl-profiling;
`physics_query` span exists; `projectiles` span + POP used. Counting would need instrumentation
(no restricted-file change made). Existing `hitbox`/`pickup_dynamics` unaffected; `projectiles`
span reduction reflects flyby + allocation reduction.)

### Spatial queries / candidates

Not directly emitted. By construction exact `ray_capsule` calls per event drop from `P` to
`k' ≤ P` (conservative superset; `k'=P` when prefilter off / everyone inside). `sphere_cast` /
`overlap_sphere` counts unchanged. Honestly reported as not measured end-to-end.

---

## 5. Tests

- **New** `scp_throwables::flyby_filter_tests` (3 tests, in `scp_throwables.rs`):
  `filter_is_a_superset_of_ray_capsule` (adversarial: touching/tangent/inside/behind/boundary/
  zero-spine/edge spheres/diagonal/swapped sides…), `filter_is_a_superset_under_randomized_fuzz`
  (200 000 deterministic LCG cases; `ray_capsule(...).is_some() ⇒ flyby_may_hit`),
  `filter_rejects_far_players`. **Would have failed without the filter being conservative.**
- `scp018_damaged` pruning equivalence is covered by existing session tests
  (`scp018_damaged` clear/retain tests in `session.rs`, scp_throwables tests) + construction
  (order-independent `retain`, identical `HashSet` membership, reused buffer).
- **Full `cargo test -p sl-game`** and **`cargo test --locked --workspace`**: green. P1a files'
  tests incl. `scp_throwables` (9), `scp018` unit (incl. moving-collider, ordering, no-double-
  register, disconnect/role lifecycle via session), firearm/scp2176, etc. 
- **Pre-existing flake (not caused):** `firearms::guard_shoots_class_d` uses `rand::thread_rng`
  and intermittently fails ("the window took the glass shots") on **baseline too** (reproduced
  ~1/6 on unmodified `308bced`; passes isolated; passes when rerun). Not related to P1a.
- **clippy** `cargo clippy --locked --workspace --all-targets -- -D warnings`: clean. **fmt**
  `cargo fmt --all` + `--check`: clean.

### Required compatibility checks
Bounce; activation (`_activationVelocitySqr`, post-collision seed, `BounceSound` before
threshold); flyby (`_prevFlybyPos`, `RecreatedVelocity`, `_damagedPlayersSinceLastBounce`
cleared on bounce, per-player-once-per-bounce, `_lastVelocity`, `_friendlyFireTime`,
`_scpDamageMultiplier`, `_flybyHitregRadius`); door/glass bounce damage (`_bounceHitregRadius`,
`_doorDamageMultiplier`, `Door`/`Glass`, sorted/deduped); fuse (`_fuseTime` after activation,
`_syncTargetTime`, `ServerFuseEnd`, `ExplosionType.SCP018`, HE effect + `GRENADE_HE`, despawn,
no stale RPC after despawn); repeated hits after bounces; role change (`is_alive`, scp flag,
`scp018_damaged` conn removal, role incarnation via `deal_damage`); disconnect (order removal,
`scp018_damaged` conn removal, attacker re-validation `players.get(owner)` + `net_id`); player
scale; spawn protect / friendly fire / god / `Kind::Scp018`; order `Session::order`; RPC recipients
(`broadcast_grenade` ready set); **clocks/catch-up unchanged**; **SCP-018 lifecycle cleanup
unchanged**; original-client 14.2.9 **not** re-QA'd here (see §7).

---

## 6. Rejected candidates (measured or proven unsafe)

1. **Ordered spatial player index / cached player BVH** — stale under per-event mutation;
   ordered-output reconstruction cost; `O(P)` build; no available `Query` type; **conservative
   scan+reject measured sufficient**. (Audit explicitly suggests investigating; investigation
   done; not applied.)
2. **Cheap reject when `order.len() < 4`** — kept as guard, but no regression baseline otherwise.
3. **Multithreading / new Worker Pool** — not built; sequential target met; ordered apply;
   `query_batch` can't express `ray_capsule`; no executor param; re-validation semantics.
4. **Reuse existing `query_batch` for flyby** — `Query` types don't include player-capsule;
   players not in `QueryView`.
5. **Caching `sphere_cast` / `overlap_sphere`** — moving colliders (doors/glass/panels);
   no invalidation; original tests sensitive to current pose.
6. **Skipping `AnimationCurve::new` re-validation** — needs `sl-mapgen`; not scope.
7. **Replacing `scp018_damaged` pruning with pure lifecycle** — retain still needed.
8. **Reducing `ray_capsule` samples** — changes exact test; `geometry.rs` out of scope.
9. **`scp018-active` sorted `Vec`+`binary_search`** — replaced by reused `HashSet` (O(J));
   (was a transient experiment; final uses reused `HashSet`).

---

## 7. Limitations & risks

- **No change to shared interfaces needed.** Nothing in `Session`, `World`, `sl-physics`, BVH,
  `query_batch`, `GameplayPreparation`, worker pool, Rapier, network, SLForge, runtime, or
  `geometry::ray_capsule`. **No integrator action required.** If `scp018-100 no-dummy` p99 noise
  is a strict gate in an isolated env, re-measure; no systematic overhead (prefilter skipped,
  scratch reused, no per-update alloc).
- **Correctness rests on conservative superset.** `flyby_may_hit` must stay conservative; any
  future edit must re-run `flyby_filter_tests`. `1e-3` pad + `Aabb::ray_padded`. Exact test
  unchanged. No NaN/Inf introduced (`origin/dir` finite as in baseline; `max=distance>EPSILON`;
  `1/dir` inf handled by `ray_padded`; `ray_capsule` semantics unchanged).
- **No end-to-end wire-fingerprint replay** inside the restricted file set. POP `mirror_bytes`
  equality + order-preservation + RPC tests are strong but not a full `sl-physics::differential`
  / protocol replay. **Recommend** integrator run Round-3 `differential replay` + official-client
  QA (`CLIENT_QA_REQUIRED.md`): SCP-018 activation/fuse, repeated hits after bounce, door/glass,
  role change, disconnect, late join, reconnect.
- **Measurement environment.** Numbers are from this contended multi-agent machine; **not final
  isolated** per task. Acceptance (`≥10% p95` @1000/1600+200; `p99≤105%`; event parity; no
  regressions) **met in these runs**, but **re-run `round3-stress-bench.py` in isolation** for
  final numbers. Windows timer quantization; span sampling limits (`dropped_samples`).
- **scp018-100 no-dummy** is noise-prone; not a target; p99 not systematically worse.
- **`guard_shoots_class_d` pre-existing flake** (unrelated).
- **Catch-up** amplification under overload unchanged (semantics); not "fixed".
- **SCP-018 flyby uses `role.position` capsule**, not real per-hitbox geometry (unchanged
  port behavior); not "improved".
- **`scp018_damaged` retain** still `O(D + J)`; not removed.
- `scp018-active` reused `HashSet` capacity retained (bounded, tiny); `hits` capacity retained.
- No `data/` changes; extracted data copied to git-ignored `data/`, **not committed**. No legal
  material touched. No processes killed; no push/merge.

---

## 8. Recommendations for the integrator

- Changes are confined to P1a files; merge independently. Re-run `cargo fmt`, `clippy -D
  warnings`, `cargo test --workspace`, and Round-3 `round3-stress-bench.py` **in isolation**.
- **Isolated final A/B:** build `runtime_session` + `runtime_session_alloc` (`--locked --release
  --features profiling,rapier-parallel`), `python -I tools/round3-stress-bench.py …
  --cases scp018-100 scp018-500 scp018-1000 scp018-1600 combined extreme-spread dense-he
  fuse-recovery …`, plus `scp018-1000/1600 + --dummies 200`, `--repeat ≥3`, `--mode sequential`,
  `--profile`; verify `equal counts and bytes`, `mirror_bytes`, POP signature; add
  `differential replay` for full event sequence; separate profiling-off timing + allocator run.
- **Not done / possible next steps (documented, not applied):** ordered `map_indexed`
  read-only flyby batch on a snapshot with owner re-validation (needs shared `query_batch`
  `Query` for player-capsule + executor param on `apply_scp018_event`; no new pool);
  `sl-mapgen` pre-validated `AnimationCurve`; optional `scp018_damaged` incremental pruning;
  reused `finished` scratch (needs `Session` scratch field; out of scope).
- `README.md` / `PLAN.md` **not modified**: task restricts allowed files; **no gameplay change**,
  nothing to list as not-ported. (AGENTS asks for README/PLAN updates for *gameplay* changes;
  integrator can note this perf-only change.)

---

## 9. Files changed

- `crates/sl-game/src/session/scp_throwables.rs` — conservative `flyby_may_hit` + ordered
  prefilter in `scp018_flyby`; reused `scp018_flyby_scratch`; `FLYBY_FILTER_PAD`;
  `FLYBY_FILTER_MIN_PLAYERS`; `flyby_filter_tests`.
- `crates/sl-game/src/session/grenade_actions.rs` — `active_scp018` → reused `HashSet` scratch
  for `scp018_damaged` pruning.
- `crates/sl-game/src/grenades/mod.rs` — `Grenades::scp018_flyby_scratch`,
  `Grenades::scp018_active_scratch`.
- `docs/round3-p1a-projectiles.md` — this report.

No changes to `grenades/scp018.rs`, to `crates/sl-game/tests/scp_throwables.rs`, or to any
non-allowed file. New unit tests are in `scp_throwables.rs` `#[cfg(test)]`
(`flyby_filter_tests`); no standalone specialized test file was needed because conservativeness
is provable + exhaustively/fuzz tested at the pure-function level and ordered output is preserved
by construction.
