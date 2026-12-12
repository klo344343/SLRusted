# Gameplay coverage matrix — current scoped evidence

This is the consolidated worklist, not an exhaustive 14.2.9 certification. Statuses below
describe only the stated scope; historical reports and tests do not establish full
client compatibility. Complete class/method mapping against the installed 14.2.9
assemblies, per-item and per-role inventories, and client hook analysis remain open.

| Scope | Original reference / Rust location | Status | Open work and priority |
| --- | --- | --- | --- |
| SCP-939 mimicry recording and ripples | Original mapping pending; `sl-game/src/scp939.rs`, `voice.rs` | Missing | P0: capture/playback, ripple sources and sound visibility; compare native flow, test client. Channel routing alone is not recording. |
| SCP-106 capture and Pocket | `Scp106PocketExitFinder`; `session/pocket_dimension.rs`, `scp106.rs` | Partially implemented | P1/P2: verify exact exit triggers, item return and client presentation. Current attack dispatch calls capture; stale README text was corrected. |
| SCP-3114 inventory restrictions | Original `IInventoryRole`; `scp3114.rs`, `inventory.rs` | Partially implemented | P0: trace all inventory operations and role restrictions, add regression and client checks. |
| SCP-079 camera, doors, energy, recontainment | Original mapping pending; `scp079/`, `session/scp079.rs` | Partially implemented | P2: pair each ability and generator interaction with original; verify client HUD and camera props. |
| SCP-018 module transition | Original `Scp018Physics`; `grenades/scp018.rs` | Known incompatible | P3: prior replay reached module switch on the same captured frame but max position error was 12.54 m across 293 custom-module samples. Contact and full-duration parity remain open. |
| HE / flash projectile movement | `PickupStandardPhysics.UpdateServer`; `grenades/`, `sl-physics` | Known incompatible | P3: prior max error 0.676 / 1.282 m respectively on one captured scenario. Classify contacts, geometry, transforms and lifecycle before changing solver. |
| Elevator panels and LCZ client effects | Original client hook mapping pending; `elevators.rs`, `decontamination.rs` | Blocked | P1/P2: owner-led graphical paired run for lock rendering, gas, sound, late join and reload. |
| Weapons, attachments, inventory and reload | Original per-weapon mapping pending; `firearms/`, `inventory.rs` | Partially implemented | P2: inventory all items and animations; compare attach/reload transitions and late join per weapon. |
| Round, respawn, spectator | Original mapping pending; `respawn.rs`, `session.rs` | Implemented, awaiting verification | P2: compare all waves, force/restart, visibility and late join. |
| Client replication and initialization | Mirror generated serializers; `mirror-proto`, `sl-net` | Partially implemented | P2: independently compare spawn order, object references, commands, RPCs, hooks, reconnect and reload. |

Authentication, map generation, human roles and all SCP abilities, facility objects,
administration, effects, audio, seasonal content and per-item coverage still need
individual entries with original methods, code paths, dependencies and evidence.
No overall completion percentage is justified.

## Core and facility inventory

The named native counterparts are starting points, not a claim that all their
callbacks have been compared. `Implemented, awaiting verification` refers to the
specific path named in the row, not all behavior of the subsystem.

| Mechanic / native entry | Current Rust | Status | Remaining work / dependency |
| --- | --- | --- | --- |
| Authentication and encrypted RA | `sl-auth`, `sl-crypto`, `sl-admin` | Implemented, awaiting verification | P2: online Central Server behavior and keys, RA permissions, reconnect; offline bot does not prove online auth. |
| Transport / batching / objects | `litenet`, `mirror-proto`, `sl-net` | Implemented, awaiting verification | P2: ordered delivery, per-observer ownership, pending target RPCs, reconnect and map reload; adaptive spawn budget remains blocked. |
| Map generation / `SeedSynchronizer` | `sl-mapgen`, `sl-proto`, extractor | Implemented, awaiting verification | P2: reference seeds and object identity ordering; graphical room placement acceptance. |
| Role and round lifecycle | `roles.rs`, `round.rs`, `session.rs`, `respawn.rs` | Partially implemented | P2: all transitions, end conditions, wave types, late join; requires inventories and replication. |
| FPC / CharacterController | `motor.rs`, `session/movement.rs`, `sl-physics` | Partially implemented | P1/P2: native predicted input, grounding, stairs, noclip, collision correction and graphical client. |
| Damage, healing, ragdolls | `damage.rs`, `session/hitreg.rs`, `ragdolls.rs` | Partially implemented | P2: handler-specific rules, hitboxes, respawn/death cleanup and event ordering. |
| Voice channels | `voice.rs`, `session.rs`, `sl-voice` | Partially implemented | P0: SCP-939 recording/replay and sound visibility; P2: radio/proximity and real client codec/playback. |
| Remote administration and console | `sl-admin`, `session/admin.rs`, `crates/slrusted` | Partially implemented | P2: reconcile `commands-full-parity-matrix.md` with registered handlers and permissions; no live Central Server acceptance. |
| Doors, elevators and lockers | `doors.rs`, `elevators.rs`, `lockers.rs` | Partially implemented | P1/P2: moving geometry, locker clip interpolation, locks, sprint interaction, client icons and late join. |
| SCP-914 | `scp914.rs`, `session/scp914.rs` | Partially implemented | P2: per-processor outputs, ownership, ammo and attachments, animation and client transitions. |
| Generators / workstation | `generators.rs`, `session/objectives.rs`, `session/workstations.rs` | Implemented, awaiting verification | P2: paired activation, SCP-079 and late-join/client presentation. |
| Alpha Warhead / LCZ | `warhead.rs`, `decontamination.rs`, session modules | Partially implemented | P2: clocks, lockouts, disable/force, late join and sound/gas; needs client. |
| CASSIE and environment | `cassie.rs`, `announcements.rs`, environmental modules | Partially implemented | P1/P2: termination variants, playback durations, hazard sources and client audio. |

## Playable SCP role inventory

| Role / native family | Current Rust and represented abilities | Status / next action |
| --- | --- | --- |
| SCP-049 | `scp049.rs`, `session/scp049.rs`: attack, sense, call and revive | Implemented, awaiting verification; P2 targeting, revive lifecycle and animation. |
| SCP-049-2 | `scp0492.rs`, `session/scp0492.rs`: claws, consume and bloodlust | Implemented, awaiting verification; P2 corpse selection and cleanup. |
| SCP-096 | `scp096.rs`, `session/scp096.rs`: rage, charge, cry, slap and PryGate | Implemented, awaiting verification; `Action::PryGate` and dispatch exist. The older matrix claiming PryGate missing is stale; P2 client and gate state. |
| SCP-106 | `scp106.rs`, `session/scp106.rs`, `session/pocket_dimension.rs`: attack routes to capture, stalk and Atlas | Partially implemented; P1/P2 exact exits, item return and client presentation. Older README text claiming attack dispatch absent is stale for this baseline. |
| SCP-173 | `scp173.rs`, `session/scp173.rs`: observation, blink, snap, breakneck and tantrum | Implemented, awaiting verification; P2 observer cone, hitbox and client animation. |
| SCP-079 | `scp079/`, `session/scp079.rs`: cameras, AP, facility interactions and recontainment | Partially implemented pending ability-by-ability review; older night coverage claiming entire role absent is stale. |
| SCP-939 | `scp939.rs`, `session/scp939.rs`, `voice.rs`: claws, focus, lunge and cloud | Partially implemented; P0 recording/replay, ripples and sound visibility; P2 client presentation. |
| SCP-3114 | `scp3114.rs`, `session/scp3114.rs`, `scp3114_history.rs`: disguise, attacks, dance and history | Partially implemented; P0 inventory role restrictions; P2 lifecycle and visual client. Older night coverage claiming role absent is stale. |
| SCP-1507 seasonal roles | `scp1507.rs`, `session/scp1507.rs` | Partially implemented; P2 seasonal spawn, revival and client presentation. |

## Items, effects and seasonal scope

`items-parity-audit.md` inventories 70 extracted item prefabs and
`effects-full-parity-matrix.md` inventories 73 schema effects; these are detailed
historical enumerations, not a current parity certification. The current source and
Round 5.5 changed portions of those inventories. Each individual row still needs
reconciliation before this matrix can be called complete. In particular:

| Scope | Evidence and known work |
| --- | --- |
| Keycards, ammo, armor, radio, lights, medicine | `inventory.rs`, `keycards.rs`, `medicines.rs`, `voice.rs` and corresponding tests contain implementations; P2 verify per-item native lifecycle, ownership and client snapshots. |
| Firearms, attachments, reload | `firearms/`, `session/firearms.rs`, `session/hitreg.rs`; P2 per-weapon animator events, shot state, attachment geometry and late join. |
| SCP-018 / HE / Flash | Known trajectory divergence in the first table; P3 independently classify contact and physics differences. |
| SCP-244 / Hypothermia | `scp244.rs`, `session/scp244.rs`; P1/P2 authored fog threshold, animation curve and exposure fields. |
| SCP-1344 observer | Historical effects matrix identifies missing `Scp1344HumanXrayProvider` observer path; current `effects.rs` includes the marker, which alone is not activation. P1 verify native provider and client. |
| Effects activation | Historical matrix names missing or partial `PitDeath`, `Sinkhole`, `AmnesiaItems`, `Hypothermia` and several client-only markers. P1 verify their current call sites and 14.2.9 applicability individually; do not treat enum presence as implementation. |
| Halloween / Christmas | `session/seasonal_objects.rs`, SCP-330, SCP-021-J and projectile modules have partial paths. P1 verify seasonal gates, candy fields, Snowball/Coal fragments and RPCs. |
| SCP-1499 | Older SCP matrix says missing. A case-insensitive text search found no `Scp1499` in the local schema/world extracts; this does not prove complete absence from the game. Check target assembly and seasonal assets before implementing or assigning P0. |
