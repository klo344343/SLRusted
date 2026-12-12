> Historical snapshot from the Alpha 3 source archive. Statements below may be superseded by the current root documents. Relative Markdown links have been rebased; original code examples and prose are retained.

# SLRusted

Alpha 3 is experimental and is not intended for production servers. The owner accepted Logicer
empty and partial reloads, firing while holding the trigger, and the other tested automatic
weapons on a9f35cd at 120 TPS. The latest shotgun timing change needs client acceptance.
Experimental Weapon Locker collider animation remains approximate; object physics and other
untested scenarios may differ from the official server. Full vanilla parity is not claimed.

On 27d49d8 the owner confirmed SCP-127 voice, draw and regeneration, shotgun reload and pump,
normal Logicer reload with the trigger held, and the tested ragdoll cases at 120 TPS. Empty
Logicer reload and interrupted shotgun reload have since received targeted server fixes and
still require client verification. Other automatic weapons have not been accepted by the owner.

Remote Admin item removal now sends the owner an inventory refresh, including when the removed
item was selected. This wire-level fix still needs acceptance with the original client; other
inventory and SCP-330 desynchronization reports remain under investigation.
Open-bolt firearms now broadcast magazine changes when firing; Logicer display and reload
behavior still require acceptance with the original client.
Shotgun reload and pump event timing now includes the extracted Animator state speed; the
reported reload and firing symptoms still require original-client acceptance.
SCP deaths from ordinary universal damage and the warhead now queue their 14.2.9 CASSIE lines.
Class-D, scientist and Chaos attacker announcements also cover the verified standard attacker
damage handlers, including firearms, explosives and Micro-HID.
Foundation attacker announcements use the captured unit name; other attacker-specific cases
remain incomplete and client playback is unverified.
SCP-939 now starts a ready grounded lunge from the received jump input; its original-client
movement and landing behavior still need acceptance. Most animated door travel remains approximate.
SCP-049 ragdoll damage data now includes its base translation byte; client confirmation is pending.
Stationary ragdolls no longer inherit an old movement sample as their initial velocity. The
reported intermittent launch after a Logicer kill still needs client confirmation.
Experimental Weapon Locker panel animation is still approximate; a local Unity capture confirms
that the actual trajectory is nonlinear, so its collision poses remain an open issue.
SCP-127 can chamber regenerated rounds without being holstered, and reload requests no longer
interrupt its first draw. Animation and voice playback still require original-client acceptance;
the reported difference between locker and Remote Admin acquisition remains unresolved.
The locker greeting is now queued before owner registration, as in a 14.2.9 server trace.
The effect of this ordering on client playback remains unconfirmed.
SCP termination announcements now request the native CASSIE background, including its start and
end sounds; audible playback still requires client acceptance.
Motor sweeps preserve tangential movement along slightly tilted walls while blocking penetration.
The owner accepted movement on e7695f1 at 120 TPS (9/9 manual checks passed). Occasional
inaccuracies were observed without a reproducible defect; untested cases are not claimed to match
vanilla. The primary Alpha 3 movement blocker is closed.
Grounded movement preserves the CharacterController's extracted skin width above its support;
this corrects a measured 6 cm difference from Unity for the tested human capsule.
The owner confirmed CASSIE and the SCP-049 ragdoll scenarios on a201005, and SCP-939,
inventory, SCP-330 and Logicer scenarios on 618bca7; these results cover only the tested cases.
The LCZ door extractor now records streamed Animator curves. Their positions and rotations were
compared with a local 14.2.9 Unity capture and now drive LCZ door collision poses when regenerated
identities are available. Other doors retain the previous approximation; behavior outside the
owner's accepted scenarios remains unverified.

SLRusted is an independent Rust dedicated server targeting SCP: Secret Laboratory 14.2.9.
The `0.1.0-alpha.3` pre-release targets Windows and Linux x86_64.
See [dedicated server configuration](../../docs/vanilla-configuration.md) for config roots, sharing and migration.
See [SLForge installation](../../docs/slforge-installation.md) for plugin layout and runtime setup.
See the [installation guide](../../docs/alpha-install.md) for private data extraction,
native binaries and offline Direct Connect. Use the [known issues](../../docs/alpha-known-issues.md)
and [client checklist](../../docs/alpha-qa.md) when reporting a bug. Include the output of
`slrusted --version`, your OS, the map seed, the steps to reproduce and sanitized logs.
Keep extracted game files and credentials out of bug reports.

The server warns when `roles.json` lacks SCP-1507 relocation data; regenerate it with the roles extractor.

Joining or reconnecting while a player wears an active SCP-1344 visor now sends its state
even after the item leaves the active slot. See the [Alpha 2 gameplay report](../../docs/alpha2-gameplay-report.md).
The Alpha 2 physics work corrects the PhysX 4.1 positional bias at SCP-018 activation.
A new native contact recording and three earlier recordings match the quantized handoff
position after this correction. Later trajectory contacts still diverge; see the
[physics investigation](../../docs/alpha2-physics.md).
The player motor also performs its grounded stick-to-ground step before beginning
gravity when it leaves support.

The final physics branch improves SCP-018's initial speculative contact and bounds the handoff
against three 14.2.9 captures. Some later contacts still diverge. The player motor uses the
crouched capsule center, applies the native horizontal dead zone and projects movement onto
the support plane. Hitscan uses the current motor and animation pose, clears rewind history on
server teleports and resolves shot claims through the waypoint's rotation and moving toy
history. Doors and other animated colliders publish their poses before item physics.

Gameplay can read accepted motor movement and Rapier pickup contact starts from
`Session::physics_events()`. The [physics report](../../docs/final-physics-report.md) records the
measurements, remaining parity gaps and release checksum.

SCP-939 receives footstep and pickup ripples from accepted motor movement and Rapier contacts.
Footstep phase markers, range, forward gait timing and pickup impact sound thresholds come from
the 14.2.9 prefabs. The phase estimate uses the forward locomotion blend. SCP-1507 relocation
steps use the extracted model thresholds and generate ripples. Regenerate `data/world/roles.json`
with the roles extractor. Model motion is estimated server-side and client playback needs verification.
The [gameplay report](../../docs/final-gameplay-report.md) covers the SCP-079 Tesla and SCP-914 fixes
and the remaining client checks.

SCP-914 consumes inventory SCP-244 jars on Rough and SCP-2176 on the Very Fine outcome that
returns no item, matching the processors' temporary pickup handling.

The security review is in progress. Local response handling rejects effects from failed
Central Server updates, cached token-key reads are bounded and reverified, and encrypted
channel debug output redacts its key. See [the security report](../../docs/final-security-report.md)
for the verification scope and unresolved Northwood requirements.

The parity branch preserves moving panel targets when another body is removed and fixes the
SCP-018 transition into predicted motion. The first predicted contact now matches all three
local Oracle throws. Later contacts still diverge. Hitscan uses separate shooter and target
rewind windows and checks visibility before forecasting shooter motion. Authentication
validates signed global badges and applies the configured visibility and permission rules.
Public verification and listing are disabled by default. See the [parity report](../../docs/full-gameplay-physics-parity.md)
and [Central Server status](../../docs/central-server-gaps.md).
The [final parity report](../../docs/final-parity-report.md) records the current Release, the local
listing checks, and the remaining SCP-018 trajectory errors.

The [consolidation ledger](../../docs/project-consolidation.md),
[coverage worklist](../../docs/gameplay-coverage-matrix.md), and
[integration plan](../../docs/main-integration-plan.md) describe the development baseline,
known gaps and validation limits. They do not establish production readiness.

Round 5.5 fixes the launch timers and layer selection of thrown SCP items, pickup attachment
updates during SCP-914, local LCZ subtitle routing, spectator eligibility, consumable clocks,
and respawn pauses. See the [Round 5.5 implementation report](../../docs/round5-5-gameplay-restoration.md)
for the candidate build and current coverage.

Round 5.4 fixes pickup spawn and wake replication, SCP-018 bounce prediction, facility device
timing, and command dispatch during scene changes. The implementation build and the remaining
acceptance scenarios are listed in the [Round 5.4 report](../../docs/round5-4-gameplay-restoration.md).

Round 5.3 sends the first active projectile motion update immediately, matches the native
grounded Noclip exit step, and adds 14.2.9 fixtures for LCZ, pickups, elevators, and Noclip.
`Start-SLRusted.ps1 -Profile Recommended` selects Round 5.3. `Round52` and `Round45` select the
preserved production releases. See the [Round 5.3 report](../../docs/round5-3-original-gameplay-restoration.md)
for the measurements and remaining client checks.

Round 5.2 adds UTF-8 launcher logging with `Start-SLRusted.ps1 -LogPath <file>`, independent
decontamination and pickup probes, and exact collider ownership for current extracts. See
[the Round 5.2 report](../../docs/round5-2-full-gameplay-parity.md) for reproduction and coverage.

Round 5.1 remains in progress. The independent Unity oracle measurements, elevator panel fixes,
Noclip limitations, regenerated local data requirements and manual client checks are described in
[the Round 5.1 report](../../docs/round5-1-unity-parity.md).

Round 5 movement, elevator and physics parity remains under investigation. Noclip transitions,
elevator panel display and independent Unity/PhysX comparisons still require work and real-client
acceptance; see [the investigation](../../docs/round5-fpc-physics-interaction-parity.md).

The [final engineering audit](../../docs/final-engineering-audit.md) covers the stabilized
connection and item lifetimes, the Windows launch profiles, and the conditions for
enabling the experimental runtime or transport.

Round 4.5 integrates the final Gameplay and Network branches. The network thread and
adaptive-fixed trial remain opt-in pending uncontaminated performance and live-client
acceptance; see [the integration report](../../docs/round45-final-report.md).

Round 4.5 real runtime diagnostics expose motor eligibility, Scheduler deferrals and Rapier
stage timing. The opt-in `phase-aware-cpu-experiment` build supports `runtime.phase_aware_cpu`
for sharing compute capacity between Gameplay and Rapier. See the [runtime correction report](../../docs/round45-real-runtime-correction.md) for profiles, launch commands and measurements.

The [Round 4 network report](../../docs/round4-final-network-report.md) records the transport
experiments, delivery checks and remaining integration limitations. The independent network
thread remains experimental and disabled by default pending Round 4.5 acceptance.

Voice routing has reproducible synthetic and local UDP load fixtures; the examined cache change was rejected. See [the network report](../../docs/round4-final-network-report.md).

Round 4 integration exposes runtime worker wall occupancy, owner assistance, fallback reasons,
scheduler decisions and last-send replication volume through the opt-in Monitor endpoint.
Monitor also shows the network thread's measured CPU, wall time and bounded queue counters;
unavailable transport measurements remain N/A.
Parallel runtime experiments and Rapier remain opt-in; performance and client acceptance remain open.

The Monitor accepts `--lang en` or `--lang ru` for its main interface labels. Some dynamic
messages and technical text remain English; visual and live-client acceptance remain open. Diagnostic JSON exports omit logs and redact untrusted
text, including paths and URLs. See [the monitor report](../../docs/round4-monitor-report.md).

The primary project repository is [klo344343/SLRusted](https://github.com/klo344343/SLRusted).
The earlier `Pawmii/SLRusted` repository is a legacy source of development history.
See the [integration v2 report](../../docs/integration-v2-report.md) for verification and remaining gaps.
Known gaps include SCP-939 mimicry/ripples, SCP-3114's inventory-role limits, several seasonal
items and full validation of `SubroutineMessage.target` against the sender. The SCP-096 PryGate,
SCP-106 Pocket item lifecycle and SCP-127 owner cleanup are implemented server-side and await the
official client. Client acceptance remains open.

SCP: Secret Laboratory dedicated server reimplemented in Rust. The server supports a partial
gameplay loop, with further mechanics and compatibility checks still in progress.

See the [implementation status and remaining work](../../STATUS.md) for the current feature checklist
(in Russian), [PLAN.md](../../PLAN.md) for the roadmap, [item status](../../docs/items.md) for item details
and the [full 14.2.9 command matrix](../../docs/commands-full-parity-matrix.md) for every registered
command, alias, permission and its implementation status.

Target game version: **14.2.9** (Unity 6000.0.43f1).

The preliminary [Round 3.5 network report](../../docs/round35-network-optimization.md) records
replication buffer cleanup, cached channel limits, explicit disconnect on rejected reliable
transport batches and reliable messages rejected by Mirror, plus a UDP ordering test and an
opt-in 1–200 socket stress smoke. Network backpressure coverage and isolated performance
acceptance remain incomplete.

The Round 3 gameplay report tracks the teleport grounding fix, Dummy join snapshots, and
the offline performance checks. The teleport checklist covers acceptance with the official
client. [Round 3 report](../../docs/round3-extended-gameplay-optimization.md) ·
[Teleport checklist](../../docs/round3-teleport-qa.md)

Verification tools, local coverage generation and their limitations are documented in
[verification infrastructure](../../docs/verification-infrastructure.md). The coverage scanner
reports static evidence; it does not establish complete or client-verified behaviour.
The oracle comparator checks fields strictly by default; exclusions and floating-point
tolerances must be chosen explicitly for comparable local reference captures.
Stable-Rust decoder properties use a reproducible seed and support local schema-aware runs;
see [fuzz results and limitations](../../docs/fuzz-results.md).
Fragmented LiteNetLib messages also have seeded two-peer loss and reordering property tests.
Existing network resource guards and unverified compatibility boundaries are documented in
[resource limits](../../docs/resource-limits.md).
Protocol replay supports seeded simulated delay, loss and jitter for local test messages;
its recorder saves only sanitized control messages. See [protocol replay](../../docs/protocol-replay.md).
The offline `sl-bot` scenarios include multi-client joins and checks for duplicate active
network IDs; a bot is not a substitute for the official graphical client.
One two-client scenario checks the recipient of an inventory TargetRPC in a bounded window.
Scenario waits continue servicing the other connected bots.
The explicit `sl-bot load --profile smoke` and `--profile stress` profiles collect optional
local metrics; details and limits are in [sl-bot scenarios](../../docs/sl-bot-scenarios.md).
Isolated version exports and comparisons are described in the
[version upgrade workflow](../../docs/version-upgrade-workflow.md).
The opt-in metrics include current Mirror connections separately from the player count;
see [observability](../../docs/observability.md) for supported measurements and gaps.
Incomplete transport fragment assemblies are sampled when metrics are enabled.
Reassembly stores received fragment parts without eagerly reserving all declared slots.
The UDP receive budget also counts connection resets and interrupted calls; `WouldBlock`
only ends the drain. `UdpHost::receive_stats()` reports how each poll handled those events,
but it does not measure packets still queued in the kernel or guarantee a tick deadline.
Local release archives use deterministic ZIP metadata; see [release process](../../docs/release-process.md).
The local bot load guide records short stress and five-minute runs, with their measurement limits.
A first [Rust event API](../../docs/plugin-api.md) supports trusted statically linked handlers for
Mirror connection events and the `Session::deal_damage` pre-application hook. It supports
handler priorities and explicit group cleanup. The optional experimental [SLForge in-process host](../../docs/slforge-architecture.md) loads C# SDK
plugins and modules in the same process through `nethost`/hostfxr and direct unmanaged
callbacks. It forwards player lifecycle and `BeforeDamage` events; `BeforeDamage` supports
modify/cancel synchronously; it has no enforced callback timeout. There is no child .NET host,
no JSON/stdin-stdout/IPC bridge, and no fallback transport on the active runtime path. Plugin
JSON manifests/config files remain file-based.
When enabled, the server console supports `slforge list`, `slforge costs`,
`slforge load <directory>`, `slforge reload <id>` and `slforge unload <id>`.
Experimental C# modules and statically linked Rust modules can register services; explicitly
declared Rust service contracts can produce a typed .NET SDK. A minimal Rust→C# ABI service
dispatch path exists for `ISlForgeAbiService`, but service lifecycle/version/dependency
contracts are incomplete. The included counter and weather examples demonstrate the service
path, not game mechanics.

Round 1.5 hardens this experimental path: only one runtime may be active per process; managed
callbacks require the owner thread and are depth-limited; contexts are reached through opaque
tokens that reject stale or unknown addresses before dereference; native input spans, UTF-8
strings and output buffers are validated; shutdown is idempotent and drops the managed host and
game-state contexts. World object handles and player handles are invalidated immediately on
destruction, scene clear and disconnect/reconnect. See the
[Round 1.5 SLForge report](../../docs/round-1-5/01-slforge.md) for the exact checks and remaining gaps.

Round 2 adds inert, typed resource-access contracts and optional per-plugin cost attribution.
The Game API is now gated by owner-command permits: CLR events, foreign threads and conflicting
nested borrows are rejected before any game pointer is dereferenced. Resource commands, plugin
epochs, patch declarations and background results are declared for a future integrator, but no
worker pool, second world or Native Patching implementation is enabled. `slforge costs` drains
bounded cost aggregates; older managed assemblies start without attribution. See the
[Round 2 SLForge report](../../docs/round-2/10-slforge.md) for the invariants, integrator actions and
verification results.

The integrated workspace passed its Rust checks and isolated SLForge smoke tests; conditional
skips and client checks are listed in the [integrated QA report](../../docs/qa-round2-slforge-integrated.md).
The Round 1.5 safety changes were verified with CLR fixtures and an embedded-CLR server smoke
run, but not with the real game client.

Remaining SLForge limitations: service lifecycle/version/dependency contracts are incomplete;
the generic binary ABI still uses intermediate buffers/copies; game-state access is restricted to
direct owner-thread console-command callbacks and is unavailable from player, connection and
damage callbacks; nested game-state and service calls are rejected. The exposed API is minimal; there is no
enforced callback timeout; Linux runtime is untested; there are no real performance benchmarks.
EXILED/LabAPI compatibility requires a separate audit against read-only sources.

The night optimization integration is still under review. Profiling and Rapier parallelism
are optional; the default build keeps sequential physics. Round 1.5 integrates dirty tracking,
SLForge safety changes and replication differential tests. These changes remain under review;
client acceptance and investigation of performance regressions are still outstanding. See the
[SLForge report](../../docs/round-1-5/01-slforge.md), [dirty tracking report](../../docs/round-1-5/02-dirty-tracking.md),
and [replication report](../../docs/round-1-5/03-replication.md).
The Round 2 replication pass split the send tick into slot-indexed authoritative payloads,
recipient lists, independent message-building jobs and bounded packed caches. The integration
adds an opt-in executor with an owner-side fallback and limits LiteNetLib's reliable backlog.
The sequential executor remains the default. See the
[Round 2 integration report](../../docs/round-2/integration/architecture.md) and the
[original replication audit](../../docs/round-2/07-replication-audit.md).

Round 2 adds an opt-in `sl-worker-pool` crate: a fixed set of long-lived workers with work
stealing, task-count and byte-budget queues, group budgets, scoped jobs, a sequential fallback,
explicit wait-cycle diagnostics, telemetry and a dependency-free benchmark harness.
One optional runtime serves packed replication and SCP-1853 visibility batches. See the
[Round 2 worker pool report](../../docs/round-2/03-worker-pool.md) and the
[worker pool audit](../../docs/round-2/03-worker-pool-audit.md). Shutdown drains accepted work and rejects later submissions; concurrent waits detect cycles atomically.

The Round 1.5 integration remains under validation. The managed host and SDK require ABI version 2;
rebuild both together. Service requests carry distinct IDs, retries retain their original response,
and profiling bounds retained records across sessions. See the
[integration review checkpoint](../../docs/round-1-5/integration/source-review.md) for the restrictions
and outstanding verification.
The Mirror message-size calculation avoids intermediate underflow, and `MirrorServer::try_new`
rejects MTUs that cannot carry a timestamped message or exceed the fixed transport MTU.

The experimental `sl_physics::query_batch` API prepares immutable, order-preserving query batches
for an external executor. It borrows the single authoritative `PhysicsWorld` read-only, stamps
results with the world instance and revision, validates inputs and executor index coverage, and has
a sequential fallback. In worker modes, SCP-1853 uses it for independent linecasts. The Rapier
step remains stable. See the [Round 2 physics query report](../../docs/round-2/06-physics-queries.md)
and the [stamped batch audit](../../docs/round-2/06-physics-queries-audit.md).

Optional profiling is capability-only: `cargo build --release -p slrusted --features profiling`
compiles spans, but the server records nothing unless `SLRUSTED_PROFILE_OUT` points to an
output directory. `SLRUSTED_PROFILE_MAX_SAMPLES` caps retained samples at 100,000 by default
(hard cap 1,000,000) and dropped samples are exported explicitly. Reports contain exact
nearest-rank percentiles over retained samples only; they are not managed/native allocation
census or process-wide wait measurements. See the
[Round 1.5 profiling report](../../docs/round-1-5/04-profiling.md) for the instrumented scopes,
overhead measurements, reproduction commands and client QA scenarios.
The integration bounds undrained records, scope name size and nesting depth. A new collection
session is refused until prior records are drained and open spans finish; open spans make a
snapshot incomplete. A leaked span can prevent further collections until process restart.
Door and Tesla idle SyncVar
comparisons avoid allocating temporary byte buffers when values remain unchanged.

The experimental `sl-multirate` crate provides independent monotonic subsystem clocks,
exact fixed timesteps with bounded catch-up, event-driven systems, timers and per-system
target/actual/deadline/backlog metrics. The worker runtime consumes wall-domain readiness events
from existing call sites and preserves their timing. See the
[Round 2 multi-rate report](../../docs/round-2/05-multi-rate.md) and the
[deep audit](../../docs/round-2/05-multi-rate-audit.md) (ready for opt-in integration, not for
production default).
Gameplay systems now have a declarative registry in `sl-game::systems`: it records resource
reads/writes, phases, rates, lifecycle scope and gameplay incorrectly gated by the network send
tick. Stamina, cooldown and status-effect expiry have pure planning helpers with explicit inputs
and outputs. The registry records the legacy order. A follow-up audit corrected the cooldown boundary to the
original expression, registered five SCP/tantrum systems hidden behind the send tick, removed
parallel-plan claims from systems that mutate state inline, and added generated differential tests
and a manual 20/64/100-player harness. See the
[round 2 gameplay report](../../docs/round-2/08-gameplay.md) and the
[deep audit](../../docs/round-2/08-gameplay-audit.md).

## Legal

The game's code and assets are owned by Northwood Studios and are not covered by CC-BY-SA
(see the game's `license.txt` and `EULA.pdf`). This repository contains **only original code**.
Everything derived from the game (decompiled code, the network schema, extracted assets) is
generated locally from your own installation into `data/`, which is git-ignored and must never be
committed or redistributed. The server talks to the real Northwood Central Server and never
emulates it.

## Layout

| Path | What |
|---|---|
| `crates/` | Rust workspace (see PLAN.md §3.2). Implemented so far: `litenet` (LiteNetLib transport, interoperable with the game's), `sl-auth` (preauthentication, Central Server token key, player authentication, encrypted channel), `sl-crypto` (ECDSA, ECDH and AES-GCM as the game's BouncyCastle code), `mirror-proto` (Mirror serialization, batching, message ids), `sl-net` (Mirror server over the LiteNetLib host), `sl-world` (item templates), `sl-mapgen` (facility layout: rooms, their networked objects and room connectors, matching the official server), `sl-physics` (the collision world of rooms and connectors with `Physics`-style raycasts, linecasts, sphere casts and overlaps by layer mask; door panels follow door states) |
| `tools/schema-extract` | C#/Mono.Cecil: game DLLs → `data/schema/schema.json` (messages, ids, SyncVars, RPC hashes, enums) |
| `tools/asset-extract` | Python/UnityPy: game assets → `data/world/`. This includes network templates in `identities.json`, item templates in `items.json`, and Facility geometry, pickup shapes, rigid-body settings and the layer collision matrix in `colliders.json`. The `colliders` target refreshes the matching `mapgen.json` as well. |
| `tools/oracle-plugin` | LabApi plugin for the **official** server: dumps generated maps and the item templates for differential tests |
| `tools/protocol-audit` | Python: static coverage table of the workspace against the extracted schema/world data (`scan`/`report`/`compare`/`check`); see [protocol coverage](../../docs/protocol-coverage.md) |
| `tools/version-diff` | Python: structural diff of two extracted exports with severity and impact hints, plus the reproducible game-update workflow (`update.py`); see [version upgrade workflow](../../docs/version-upgrade-workflow.md) |
| `tools/litenet-harness` | Runs pieces of the game's own code (LiteNetLib, cryptography, NetDataWriter, Mirror serialization) as references for `litenet`, `sl-crypto`, `sl-auth` and `mirror-proto` |
| `tools/random-vectors` | Generates `System.Random` reference vectors from the real .NET runtime |

## Generating local data

```sh
SL="D:/SteamLibrary/steamapps/common/SCP Secret Laboratory Dedicated Server"

# network schema
dotnet run -c Release --project tools/schema-extract -- "$SL/SCPSL_Data/Managed" data/schema/schema.json

# world data
python -I -m venv tools/asset-extract/.venv
tools/asset-extract/.venv/Scripts/python -I -m pip install UnityPy TypeTreeGeneratorAPI
tools/asset-extract/.venv/Scripts/python -I tools/asset-extract/extract.py "$SL/SCPSL_Data" data/world
# Animated locker panels, seasonal objects and the OH-58D use separate extraction targets.
tools/asset-extract/.venv/Scripts/python -I tools/asset-extract/extract.py "$SL/SCPSL_Data" data/world lockers
tools/asset-extract/.venv/Scripts/python -I tools/asset-extract/extract.py "$SL/SCPSL_Data" data/world seasonal
tools/asset-extract/.venv/Scripts/python -I tools/asset-extract/extract.py "$SL/SCPSL_Data" data/world chopper
# Re-run the collider extraction for animated OH-58D capsules and PitKiller volumes.
tools/asset-extract/.venv/Scripts/python -I tools/asset-extract/extract.py "$SL/SCPSL_Data" data/world colliders
```

`data/world/server_roles.json` (the badge colours of `ServerRoles`) is written with the rest;
`extract.py ... server_roles` writes only it. Without it badges fall back to the default colour.
For SCP-939's physics-driven ripples, regenerate `data/world/items.json` and `roles.json` with
`extract.py ... items` and `extract.py ... roles`.
On 14.2.9 the full extraction can report 31 typetree failures for
`KeycardWordsCollection`; the item extractor reads those collections through its raw-data fallback.

## Running the server

Idle mode uses a separate simulation clock for door cooldowns, AHP, regeneration, effects,
generator progress and rigid-body physics. Transport, authentication and network-clock deadlines
(including grenade fuses) continue in real time.

On Windows, after building and generating the local data, double-click `start.cmd`.
Build and launch from the same checkout. Each Git worktree has its own `target/release` binary;
running `start.cmd` in another checkout can launch an older build without the current fixes.
It starts the release binary from the project directory. Connect through the game's
Direct Connect menu to `127.0.0.1:7777`. Type `quit` in the server console to stop it.
Settings can be set in the game's AppData config or `slrusted.toml`; flags such as
`start.cmd --offline` are supported.

Needs `data/schema/schema.json` and `data/world/identities.json` (see above).

```sh
cargo run --release -p slrusted -- [--config slrusted.toml] [--bind IP] [--port N] [--data DIR] [--seed N] [--slots N] [--tickrate N] [--title TEXT] [--offline]
```

`slrusted.toml` is created with commented examples on the first start. Uncommenting a section
makes that whole section override the game config. Available settings include
the listening address (`bind`: `0.0.0.0`, `127.0.0.1`, an interface's address, or `::` for
IPv6), port, slots, tickrate, online mode, data directory, seed, lobby countdown, player list
title, team queue, SCP overflow, late joining and authentication settings. Command line flags
override the file.

The server authenticates players with the Central Server's token key. The last verified key is
cached in `data/cache/` (checked against the master key again when loaded), so the server
starts without waiting for the network; a fresh key is fetched in the background at start and
every 6 minutes. Use Direct Connect (`127.0.0.1:7777` locally) with the default configuration.
`--offline` skips authentication (the client must be in offline mode too).

`[central_server]` controls listing separately from player authentication. `listing` defaults to
`false`. An authorized public deployment can set `listing = true` and an explicit `address`
while online. `port` overrides the advertised port. `pastebin` and `contact_address` supply
listing information, with a fallback to `contact_email` for the address. Run `!verify static`
or `!verify dynamic` from the server console when the approved setup requires verification.
Northwood approval is required for public deployment. `refresh_keys = false` uses the last
locally cached, master-signed key for online direct connections without fresh key requests.
These settings are applied at startup.

What works: preauthentication, the map seed (the client generates the facility), the Facility
scene objects, the networked objects of the rooms and the room connectors (doors, lights,
windows, workstations...), the host player, joining players and their authentication, and the
player list title (`--title`, red "SL: Rusted" by default), the lobby countdown and the round
start (`forcestart` in the console), round start roles for humans (Class-D, guards, scientists)
with their spawnpoints, role sync, player stats (health...), and movement relay between players.
The server keeps its own copy of each player's movement: it follows the client's position at the
role's speed (humans), stops at walls and overrides the client's position when it gets too far
ahead (`FpcPositionOverrideMessage`, 0.4 s cooldown); stamina drains while sprinting (0.05/s after
the 3 s spawn immunity, none while Invigorated, more with body armor and more still for
civilians), regenerates after a second and turns an exhausted sprint into walking for others; the
`[gameplay] stamina_balance_*` settings change it. Shots hit the role's `HitboxIdentity` colliders.
With a local `data/world/hitbox_poses.json`, human roles with empty hands use captured poses for
standing, steady walking in four cardinal directions and forward sprinting. The capture also covers
stationary takeoff, airborne poses and landings within the sampled flight times or from the settled
airborne pose. Rust advances the captured tracks with the server simulation clock. Turns, blended
movement, jumps with horizontal movement, item layers and SCP poses still need native coverage.
Falls end in the role's `FallDamageSettings`
damage and `FpcFallDamageMessage`. The height is the server's: it falls with gravity, jumps when
the client sends the jump bit, stands on what a sphere cast finds below the capsule and steps up
as far as the controller's step offset allows. Beyond the horizontal dead zone, the motor checks
the claim against horizontal and vertical limits before issuing an override. Walls stop the
capsule a skin width short (sphere casts of its end spheres, the
lower one above the step offset) and it slides along them. SCP movement modules give their own
speed: SCP-173 its normal or breakneck speed and none once observed for 0.4 s, SCP-049, -049-2
and -106 their walk speed, SCP-096 its docile 3.9 m/s, slowing to 3.3 m/s while distressed or calming, 8 m/s enraged and
18.5 m/s while charging. The motor uses the role's slope limit and crouch height. Equipped firearms can
modify sprint speed and stamina cost according to attachment weight. Micro-HID uses its
prefab's movement cap and stamina penalty. `PocketCorroding` slows movement and disables
sprinting, and `RainbowTaste` reduces the slowdown from `Disabled`. All 14 firearms sync ADS after
the draw animation's `Equip` event. Automatic firearms suppress ADS during reload and unload and
preserve animation progress when the draw or reload rate changes. Their server-side bullet spread
uses the ADS transition, movement and subsequent shots. The owning client applies the ADS movement
limit. The Revolver fires its cylinder double-action or cocked, the Shotgun pumps two barrels and loops its reload, the Particle Disruptor schedules its single and rapid beams from the animation, and SCP-127 regenerates its magazine and levels up with damage. SCP-127 also sends its native owner-registration and voice-line RPCs from the extracted prefab data: all nine triggers, including the Pickup/Chamber animation event, choose a built-in client translation, priority and repetition state. Its per-owner tier record is reset on death or disconnect even when the gun has changed hands, matching `Scp127TierManagerModule`. Audible playback and subtitles still require official-client QA.
Hitreg uses the prefab's model rotation offset
and adjusts the firing origin with the camera during supported crouch states.
Regenerate `identities.json` and `roles.json`
with `extract.py ... identities` for the effect, role speed and fall damage settings. Older
extractions without `Disabled.SpeedMultiplier` keep this server-side modifier neutral. The
server console runs the game's console commands and, with a `/` in front, Remote Admin commands (see "Remote
Admin" below), for example `forcestart`, `/forceclass 2 Scientist`, `/give 2 23`,
`/wave spawn ntf`, `/decontamination force`, `/warhead detonate`, `players`, `quit`. Players
are addressed by player id (`players` lists them; the host is 1). Starting loadouts (scientists, guards), selecting items,
and doors opened by their buttons or panels with the keycard in hand (doors that need more deny
with a beep), SCPs at round start (SCP-173, 106, 049, 096 and 939: selection by tickets and
preferences, spawnpoints, health and hume shield). SCP-173's abilities: observers freeze it
(view angle per the client's aspect ratio), the blink and its teleport, the neck snap and the
teleport kill, breakneck speeds; a kill turns the victim into a spectator with the death screen and
leaves a ragdoll. Walls and closed doors hide SCP-173 and the teleport finds its landing like the
game (the collision world, built in the background at start); player hitboxes are capsules and
SCP-173 can spawn a tantrum. Damage: health and hume shield per player synced as stats, hitbox
multipliers, body armor and SCP armor, friendly fire (`[gameplay]` in the config), death
screens and ragdolls. Firearms with an automatic action (COM-15/18/45, FSP-9, Crossvec, E-11-SR,
AK, Logicer, FR-MG-0, A7): attachments (the player's preferred setup, their parameters), the
magazine and chamber, the first draw cocking, the fire rate queue, reloading and unloading timed
by the weapon's animation events, server hitscan from the backtracked camera with bullet spread,
walls and damage falloff, hitmarkers and damage indicators, and the impact effects of each hit
(`ImpactEffectsModule`): tracers, bullet holes on walls and doors, glass cracks on both sides of
windows, and blood with the hit reaction on players (on the first hitbox of the hit type, as
player hitboxes are capsules). Damage hitboxes live in a private query-only physics world and never
become Rapier bodies or movement colliders; the extracted `Player`/`Hitbox` layer masks do not
intersect. See [the physics QA report](../../docs/qa-physics-round1.md) for the verified invariants.
A second reload request during an active automatic or shotgun reload is rejected without
stopping the existing reload on the client. This sequence still needs verification with a real
client.
Automatic reload requests are rejected while shots are queued or the fire-rate cooldown is
active; a reload no longer preempts a shot already accepted into the queue.
Queued shots survive a brief holster on the same inventory item and time out after a longer
switch. Dropping the weapon clears pending requests before its serial can change owners.
Logicer unloading follows its extracted magazine-removal event even though its animation has no
separate chamber-unload event; client verification remains pending.
Magazine-dependent reloads with a direct, terminal controller transition use the selected
attachment's animation and events (including the E-11-SR extended magazine). More complex
transition paths still use the existing approximation and need client verification.
Set `SLRUSTED_SHOT_TRACE=1` to log rejected automatic-action shots with the reason, serial,
module IDs, magazine and chamber state, animation and ADS state, and last-shot time. `command_id`
is a server-generated sequence per weapon instance, not a field from the client protocol. The
diagnostic is disabled by default and does not record authentication data or shot positions.
See [the shot rejection audit](../../docs/firearm-shot-audit.md) for the confirmed fixes and remaining
client and protocol checks. The per-`ItemType` status and the ammunition lifecycle are in
[the item parity audit](../../docs/items-parity-audit.md); the Revolver and Logicer findings are in
[their own audit](../../docs/revolver-logicer-audit.md).
Firearms are now split into archetypes (Automatic, Revolver, Shotgun, Particle Disruptor and
SCP-127) over the shared attachment, inaccuracy and audio-penalty modules, with templates and
state read from the extracted item data; a weapon's weight is its template `BaseWeight` plus the
active attachments, and human Hume Shield providers (SCP-127, SCP-1509) sync `HumeShieldStat`
(id 4). The hitscan executor covers single rays, buckshot pellets and the Disruptor beam, and
stops at walls, doors and windows; impact effects cover tracers, bullet holes, glass cracks and
blood. All five archetypes act: the automatic guns, the double-action Revolver with its per-chamber
cylinder and speedloader reload, the pump Shotgun with its two cocked barrels and looping
reload, the Particle Disruptor with its energy magazine, scheduled beams, discharge confirmation,
last-charge destruction and registered firing-clip indices, and SCP-127 with its regenerating
magazine and damage-driven tiers. SCP-127 also sends the extracted voice-line manager RPCs for
owner registration, greetings, draw/chamber animation events, bad aim, idle chatter, owner death,
kills, tier-ups, spawn waves and SCP terminations; the client owns the audio clips, positional
sources and subtitles. Audibility, range, late join and round-restart behaviour remain
`CLIENT_QA_REQUIRED` (see [the client QA checklist](../../CLIENT_QA_REQUIRED.md)).
The Micro HID runs its full cycle (wind-up, beam, charge beam and overcharge explosion), including
the 30° broken cone, the controller-order input priority, the client backtrack of the shooter
and every victim (including multi-target charge damage), the player-hit hitmarker, the
charge-handler `Disintegrate = false` byte, glass damage with a direct hitmarker along the beam,
pedestal pickup-serial registration with a late-join snapshot, prefab sound emission ranges by
phase, and the SCP-079 reward; as in 14.2.9, windup itself is not replayed to late joiners. The
Jailbird has its swing, charge, wear and broken explosion, and SCP-1509 its melee, Hume Shield and
spectator resurrection. The Marshmallow Man swing is server-authoritative with the prefab's
0.91 m sphere, 90 damage, tolerant 0.7 s cooldown, a strictly client-claimed backtracked target and public hit/swing RPCs;
an SCP killed by it gets the native CASSIE termination line with translated subtitles. An evil
marshmallow's empty autosync cackles: a public RPC with the native 7 s cooldown doubles and
`TraumatizedByEvil` for nearby players on Halloween; an evil kill adds 100 AHP directly to the
owner's evil process and holding one heals 3 HP/s. A marshmallow selects itself when added and
every frame, blocks inventory selection, disarming and pickup search, cannot be client-dropped
while equipped, and an evil one grants `ScpOverride` door access. `ServerRequestHolster` sends
the public byte-2 RPC; the 1.1 s turn-back animation itself remains client-side. An active
`MarshmallowEffect` multiplies incoming damage by 0.75, blocks sprinting and raises movement to
1.55x; at 1.1 s left its intensity becomes 255 and the equipped marshmallow requests the holster
(`0 -> 255` does not). The effect's 0.5 speed limit is local-player only and is not copied to the
dedicated server.
SCP-021-J marks held marshmallows evil. SCP-018 and SCP-2176 have server-side collision and detonation, SCP-1853
applies danger stacks, Poisoned and modifier effects, and the seasonal
throwables (snowball, coal and SCP-2536's special coal) precompute their flight, sweep it for
player hitboxes, deal the snowball's direct damage and push, and teleport a coal-struck human onto
the nearest SCP. The extractor now records their collision mask, destroyed-object fragments and
cooked snowball settings; regenerate `data/world/items.json` (`extract.py ... items`) before those
fields are used by the runtime.

SCP-330 supports the bowl, individual candy selection, transfers, eating, common candy
effects and the black candy's teleport out of the Pocket Dimension. `addcandy <player> <color>` grants a specific candy. SCP-1344 supports wearing,
inspection and timed removal. SCP-244 supports deploying, retrieving and breaking jars. Fog
grows within room renderer bounds and expands into connected rooms through open doors. Fog
follows the animated panel displacement (`GetExactState`), not the target state. Hypothermia affects damage, movement, searching,
and automatic firearm draw, reload and ADS speed. Exposure blocks and eventually drains dynamic
SCP Hume Shields. Percentage-based shields regenerate outside fog after their damage cooldown.
A positive-duration
`/effect Hypothermia <intensity> <seconds> <player>` synchronizes the start and end of forced
exposure. Regenerate `data/world/mapgen.json`, `identities.json` and `roles.json` with the
`colliders` and `identities` extractor modes for room bounds, door positions, and weapon and shield
parameters.
[Item details and remaining mechanics](../../docs/items.md).

Breakable windows now take damage: bullets (scaled by distance like any destructible) and HE
blasts set their `IsBroken` SyncVar and disable their collider group, and an SCP's damage is
refused when `_preventScpDamage` is set. HE blasts also damage doors by `_doorDamageOverDistance`
without a line-of-sight check; bullets leave doors alone, as door panels are not `IDestructible`
in SCP:SL. Colliders of door panels and windows are grouped by their object's net id.
Door panels follow their Animator instead of snapping to `TargetState`: opening keeps the
colliders solid and slides them with the leaves, closing turns them into triggers until
`AnticheatPassageApproved` stops approving passage (`BasicDoor.GetExactState`, interrupt
thresholds per door class), and a destroyed door disables its group while a repair restores it.
The static BVH is never rebuilt: panel colliders carry swept bounds (closed ∪ open) used only for
broad-phase culling — the narrow phase always tests the collider's current pose, so the swept box
is never a solid wall — and only the moving group's few colliders are re-posed each frame. Panel
paths are rebased onto the room/connector root so they match the colliders of doors embedded in
rooms as well as connector doors. Timings and panel travel come from the
extracted AnimatorController; the intermediate curve is a documented linear approximation (the
compressed clip is not decoded), and `exact_state` normalizes the travel to `_stateMaxDis`.
Set `SLRUSTED_DOOR_TRACE=1` for door collision-state changes (or `SLRUSTED_DOOR_TRACE=<net-id>` to
also dump that door's panel collider positions at each progress change) and `SLRUSTED_MOTOR_TRACE=1`
for the movement module's sweep contacts, divergence and position overrides (both off by default;
the motor trace only logs when the contact or divergence changes, not every tick). The server logs
`door panels: N/M door groups animated` at startup.
Motor trace lines include server time, so `SLRUSTED_MOTOR_TRACE=1` and
`SLRUSTED_SHOT_TRACE=1` can be compared by connection and time when investigating corrections.
An extracted-facility test covers walking and firing the FSP-9 without position corrections;
the reported client teleports have not yet been reproduced or attributed to firing.
The FPC motor uses scaled Unity time: in idle mode it advances at 0.01x wall speed, like the
original, instead of running gravity, stamina and the speed cap 100x too fast. Deterministic
tests on extracted Facilities cover packet rate, delay, jitter, loss, duplicates, tickrate,
sharp corners, yaw-only turns at a wall and in a corner, an idle tick, and negative
teleport/speed-hack controls. A real client with a captured `SLRUSTED_MOTOR_TRACE=1` is still
required to close the original corner report; see [the movement/physics parity
audit](../../docs/movement-physics-parity-audit.md) and [the physics QA report](../../docs/qa-physics-round1.md)
for the checklist. Synced yaw is resolved in `Motor.ReceivedPosition.WaypointId`, as in
`FpcMouseLook.UpdateRotation`, so a turn against a wall or inside a rotated elevator chamber does
not put the camera or damage hitboxes into the stale accepted-pose frame. The motor trace now
carries `yaw`, `rotH`, `rotV`, the received/accepted waypoints and the per-axis server-minus-client
`delta`; no teleport threshold, correction delay or smoothing was added. See
[the second physics QA report](../../docs/qa-physics-round2.md).
Regenerate `data/world/identities.json` (`extract.py ... identities`) for the door animation data.
The Outside OH-58D's capsules are one moving collision body driven by the extracted
`Startup`/`Landing`/`Landed` root curves and `OH-58D.controller` transitions; their `Colliders` node
follows `m_IsActive`, so parked colliders are solid and the flight phase is not an invisible wall. Set
`SLRUSTED_CHOPPER_TRACE=1` to log its state, activation and first body pose. Client acceptance of
the animation remains open; see [the second physics QA report](../../docs/qa-physics-round2.md).
Regenerate `data/world/chopper.json` (`extract.py ... chopper`) and `data/world/colliders.json`
(`extract.py ... colliders`) for this fix.
Facility geometry fixes: ProBuilder wall/floor colliders (whose `MeshCollider.m_Mesh` is null in
the build) are reconstructed from the `ProBuilderMesh` component, so room walls block again;
objects `StaticBaker` extracts from a room (every breakable window, doors, lockers...) spawn with
their accumulated lossy scale, matching the client's visual size; and seasonal `ClutterSpawner`
holders are destroyed on a normal (no-holiday) map, so their colliders no longer act as invisible
barriers. HCZ `BreakableDoor` wall panels (`WallableSmallNodeRoomConnector`) are detected with the
game's 0.4 m Default-layer raycasts: the `_syncBitmask` SyncVar shows the panels that fill the gap
beside the door frame, and their colliders block players and pickups. See
[map geometry findings](../../docs/map-geometry-findings.md). Regenerate `data/world/colliders.json` and
`mapgen.json` with `extract.py ... colliders` for these fixes.
Elevators: a chamber per group, called from the floors and inside, closing and opening their
floor doors while travelling. The server carries each passenger's continuous position with its
chamber's waypoint, including rotation and the transfer between shafts, before movement sweeps;
waypoint-relative movement history follows the chamber as well. The generated-map tests cover
passengers, floor doors and repeated trips, but official-client acceptance is still pending.
The Nuke01, Nuke02 and Cargo chambers now animate their inner leaves using the `_doorAnimator`
travel extracted into `elevators.json`: the leaves are grouped by the chamber's net id, stay on
the original `Default` layer, follow the cabin and are solid only while closed. Gate cabins have
no collider on their animated leaf and gain no phantom panel. Regenerate
`data/world/elevators.json` with `extract.py ... identities` (or `colliders`) for this to work.
Both targeted extraction modes write that file. Older exports without `door_panels` are reported
as outdated and elevators are disabled until the file is regenerated.
See the [surface elevator investigation](../../docs/surface-elevator-collision-fix.md) and the
[physics QA report](../../docs/qa-physics-round1.md). SCP-173's gate unlocks (and opens) 25 s into the
round.
LCZ airlocks initialize with one leaf open and switch both leaves when either door is used.
Floor pickups are network-spawned from the item distributor with their type, serial and pose.
One Rapier world simulates distributed, dropped and thrown pickups using their extracted
colliders, including firearm world models and installed attachments. Its contact geometry
includes Facility solids, door panels (sliding with their door's animation), breakable windows and moving elevator chambers.
Sleeping pickups stay in the world and wake on contact or impulse. The initial physics
SyncList, active physics RPC and sleeping SyncList use the game's waypoint-relative pose and
velocity encoding. Search, inventory and despawn continue to use the pickup's existing net id.
Elevator pickups follow the cabin waypoint's frame at each fixed step, including the transfer
between shafts. Set `SLRUSTED_ELEVATOR_TRACE=1` for chamber sequence and passenger movement;
combine it with `SLRUSTED_MOTOR_TRACE=1` for movement rejections and sweep contacts, or with
`SLRUSTED_PHYSICS_TRACE=<net-id>` for per-step pickup contacts and the matching network trace
(`=<locker group>`, starting at `0x8000_0000`, dumps a container flap's panel poses).
Regenerate `data/world/colliders.json` with `extract.py ... colliders` to enable this backend.
The command also refreshes its matching `mapgen.json`. The [physics benchmark](../../docs/physics-benchmark.md)
covers the cost of map loading, contact solving and replication. The [physics tuning report](../../docs/physics-tuning.md)
describes the PhysX sliding comparison and the optional per-item server and Mirror trace.
Door and gate colliders travel with the animated leaves, so the server sweeps against the
continuous player pose instead of its 1/256 m network copy; see the
[door collision report](../../docs/door-collision-stability.md).
Humans can search and collect ordinary floor items (keycards, medical items, radios, grenades,
items without a category) and every firearm with an extracted template (only the automatic ones
act, as described above): the server validates distance and inventory capacity, reserves
the pickup for one player, waits for the search timer, preserves its serial, and removes it
for all observers. Abort, walking away, role changes and disconnects release the reservation.
Searches use armor-adjusted category limits and server-time durations without latency
compensation. All five ammo types support partial collection and dropping: any remaining rounds
stay in the original pickup. A manual drop raises a small stack to half the prefab's `SavedAmmo`,
splits it at `MaxAmmo` and spawns pickups with the prefab's weight and generated serials; death, disarm and
capacity drops send the exact reserve without that minimum. An empty ammo pickup is destroyed
once its search ends. Armor collection replaces the old vest, synchronizes its wearable appearance and drops
inventory/ammo exceeding the new capacity instead of deleting the excess.
Medkits heal 65 HP; painkillers and SCP-500 use the extracted regeneration curves (SCP-500 also
heals 100 HP immediately). Consumable activation, cancellation and removal are timed by the server;
healing is capped at the role's maximum health. Adrenaline restores stamina, adds 40 AHP,
grants eight seconds of Invigorated and clears `AmnesiaVision`. SCP-207 heals 30 HP, refills
the stamina, raises the movement speed and stacks up to four intensities, ticking damage over
the extracted stack values and the movement state, except under `Vitality`; Anti-SCP-207 heals over its own stacks, grows the artificial
health once the health is full and saves its drinker from a lethal hit (1 HP, 0.75 s of damage
immunity, 2 s against tesla). Mixing the two colas disables the fresh drink and explodes the
drinker after 1.05 s. Medicines clear the grenade effects they cure in SCP:SL.
HE and flashbangs use the server-timed pin, weak/full throw and cancel protocol. The same
Rapier world handles their contacts, bounce and rotation, with CCD enabled for fast throws.
The server replicates the projectile pose and fuse. HE damage checks cover, breaks windows,
damages doors and applies impulses to exposed rigid bodies in the extracted detection mask.
Older collider exports keep the legacy grenade flight path. SCP-018 plays the pre-activation
bounce RPC and switches the client to its `Scp018Physics` module with the 14.2.9 prediction
RPC format; after activation the server follows the same queued bounce points as the game
instead of continuing the ordinary pickup integration. Only real sphere-cast hits (or leaving the
waypoint range) become predicted points, so 0.1 s free-flight steps are not replayed as audible
bounces. The exact predicted trajectory, bounce audio and pickup/throw behavior in the graphical
client still need acceptance testing; see the [network QA report](../../docs/qa-network-round1.md) and
the [round 2 audio report](../../docs/qa-network-round2.md).
Supported firearms keep one state by serial on the ground and in inventories: attachment code,
magazine, chambered rounds and action flags. Pickup does not refill or recreate the weapon;
late joiners receive the same state for ground and owned firearms. Map firearms start with a
full magazine and default attachments. Ordinary items and supported firearms can be dropped
and collected by another player. Ordinary drops spawn stationary near the player.
Custom keycards now keep their permissions and graphic details by serial across pickup/drop
and late joining. Use `givecard <player id> <ItemType> <settings.json>` in the server console;
for example `givecard 2 KeycardCustomTaskForce examples/custom-card.json`. RGBA colors are
byte arrays. Rank and wear indices are validated against the selected prefab's variants;
only details present on that card model are used.
Keycard and firearm inspect requests use the native Autosync messages. Keycard inspection
state is cleared on holster and sent to late joiners; firearm inspection uses each prefab's
inspector component and extracted animation transitions. Client rendering, interruption timing
and spectator behavior still need graphical client verification.
Permission-protected door interactions send the held card's native success or denial event,
including the Chaos card's detailed display message. Some unnamed connector doors still report
an unknown requester name on that display. The Surface Access Pass grants ExitGates from its
prefab, cannot close an open door, is consumed by a successful use and removes itself after
2.38 s or on holster; a used pass is destroyed instead of dropped.
Protected locker chambers, generator unlocks and the warhead reader also send the card-use
event. Their serialized requester names are not extracted, so the Chaos card's extra requester
display is still missing for those interactions.
Radio enable/range commands and battery drain are synchronized and survive ownership
changes; ground radio visuals follow its enable/range state. In SCP-914, OneToOne and Fine
refill the battery to 100% on the same serial without changing enabled/range mode: a held radio
sends the native status diff, a ground radio moves with no status message. Voice relays the player, SCP,
spectator, overwatch, lobby, intercom, SCP-939 mimicry and SCP-1576 channels through the game's
own module chain. Proximity is heard within 36 m indoors and 70 m on the surface (the listener's
zone picks the range) and only between roles with a first-person body. SCP-268's `Invisible`
effect hides a speaker from proximity, and an active SCP-1344 visor on the listener ignores both
that invisibility and the range. Intercom routing uses its own distance and state rules,
honours the admin override (`icom`, `intercomtext`) and follows the `Intercom.State` lifecycle.
Overwatch's per-channel mutes and spatial audio setting are kept per connection. Transmitting drains the radio and provides the talker's position. The SCP-1576
headset transmits for 30 s after its four-second use and then rests for two minutes per serial.
Spectators get a `SpectatorWarningMessage` in the last two seconds of the use and one update after
the last headset stops; overlapping uses are deduplicated by serial.
Dropping, holstering, removing, dying or changing role with a transmitting headset runs the
server-side `OnHolstered`/`ServerStopTransmitting` first (broadcast cancel plus the owner cooldown
and a cleared `CurItem`), so the inventory refresh that removes the instance never reaches the
client while its stopwatch is still running — the official client would otherwise throw from
`Scp1576Item.ServerStopTransmitting` and disconnect. The dropped headset spawns a pickup with its
serial preserved and can be picked up again.
Flashlight/lantern toggles are authorized against the held serial, broadcast and included in
late-join snapshots. Coin flips use a server-selected result and a 0.6 s cooldown.
`CmdConfirmAcquisition` is handled: after the client creates its item instances from
`TargetRefreshItems`, it confirms the acquisition and the server runs each item's
`ServerConfirmAcqusition` once — the radio sends its status message, the SCP-330 bag refreshes
its contents (an empty bag removes itself), and a firearm resends its attachment code. Repeated
confirmations and serials the sender does not own do nothing; a malformed payload disconnects.
Regenerate item metadata with `extract.py <SCPSL_Data> data/world items` for radio drain rates,
custom-card variant counts, armor limits, medical regeneration and thrown grenades.
Regenerate `identities.json` with `extract.py ... identities` after updating to get airlock links,
generator permissions/timers, warhead scenarios and the exterior panel's interactable colliders.
Structures and lockers: the structure distributor's lockers, SCP pedestals, wall medkits, rifle
racks, the experimental weapon locker, generators and workstations are network-spawned at their
spawnpoints, and the lockers built into rooms are registered. Lockers are filled by their loot
tables. Chambers open and close with `CmdServerInteract` (distance checked, the door animation
time as cooldown), need every permission they require from the held keycard (SCP pedestals:
checkpoints and containment level 2; gun lockers: armory levels), and deny with the locker's
beep RPC. Their items stay locked until the chamber is first opened, and chambers that spawn on
first opening spawn their items then. The Micro-HID pedestal never opens; its Micro-HID unlocks
when the room's keycard door opens. Structures and items waiting for a named door spawn when
that door first opens.
Interactions resolve the way the client addresses them: an interact collider belongs to the
door or locker it targets, not to the object that carries it, so the SCP-330 chamber's control
desk panel opens the inner door six metres away, and a nested door is reachable through its own
identity. `SLRUSTED_INTERACT_TRACE=1` logs every refusal with its reason. Container flaps
(locker chambers, the SCP-268 pedestal's glass, the SCP-127 lid) swing solid with the animation:
`tools/asset-extract ... lockers` writes `data/world/locker_anim.json`, `LockerPanelSet` turns it
into per-placement collision groups, `sync_locker_physics` drives `set_group_progress` in both the
BVH query world and the Rapier map, and the chamber's interact point rides the moving collider; see
[docs/interaction-collider-routing.md](../../docs/interaction-collider-routing.md).
LCZ decontamination: the controller's phases (extracted from the scene) run from the round
start. Each announcement's subtitles go to players in the zone and their selected spectators, and the final one goes to
everyone. At the evacuation phase, the zone's doors with a `DoorEventOpenerExtension` open and
its checkpoints lock open. At the end, the zone's doors close and lock, the four LCZ elevators
lock and go up, and every living player whose last known zone is LCZ gets `Decontaminating`.
That effect ticks for a tenth of max health plus 5 more each tick, until the player dies or
leaves. `decontamination enable` resets all of it, and `gameplay.disable_decontamination` turns
the countdown off. Rooms are looked up by grid cell, then (as `RoomUtils.TryGetRoom`) by the
room colliders 15 m above and below, so multi-cell rooms, shafts and the surface resolve. Not
ported for decontamination: the automatic broadcast
(`auto_decon_broadcast_enabled`), the time offset and the CASSIE line for SCPs lost in it.
Regenerate `identities.json` (`extract.py ... identities`) to get the phases, the door
extensions and effect tick intervals.
Alpha Warhead: the interior lever and cancel button, exterior keycard reader and activation
button use the extracted collider positions and permissions. Start/resume scenarios come from
the scene, with cancellation cooldown, the final ten-second cutoff, subtitles, door/gate locks,
blast doors, detonation damage and the shake RPC. Surface players survive except inside an
elevator cabin; the round summary includes warhead kills. Detonation disables decontamination
and resets all four reinforcement timers to 210 seconds. The `[warhead]` settings also support
automatic start and locking. Deadman Switch uses exhausted wave tokens, its extracted scenario,
native SCP healing and late-join state sync. Detonation removes spawned SCP-244 pickups.
Generators now unlock, open, start, stop, decay progress and engage using the prefab timings.
Engagement grants its original activating faction an objective reward while SCP-079 exists.

SCP-079 is a playable role: it spawns without a first-person body (the hub parks at y 6000 like
the original), starts on the "079 CONT CHAMBER" camera of the generated HCZ_079 room with full
tier-0 auxiliary power, and every facility camera and speaker of the current seed is registered
with the same position-sorted `SyncId`s the client computes. Camera switches cost auxiliary
power by the original distance/floor/zone formula, rotation and zoom sync at the client's 15 Hz,
and the map, breach scanner and speaker subroutines keep their state for spectators and late
joiners. Abilities act on the real facility objects through the existing door/elevator/Tesla/
light systems: opening and closing doors (cost sheet by required permission), locking one door
(aux regen pauses, a closed locked door drains power), room lockdown, room and zone blackouts,
sending elevators, firing the Tesla gate in the camera's grid cell, and pings. Experience and
access tiers follow the prefab thresholds; termination, human-blocking and teammate-protection
rewards grant it, and `addexperience`/`setexperience` (`addexp`, `setexp`, `exp`) manage it from
Remote Admin. A Ghostlight shattering in the camera's room loses the signal. The recontainer
announces generator progress and the overcharge through CASSIE with translated subtitles, kills
SCP-079 with the Recontained death translation crediting the glass attacker, cuts HCZ power for
the lockdown duration and restores it (elevator destination doors reopen). Voice: SCP chat on
the primary key and the room speaker on alt (Proximity from the nearest speaker), and SCP-079
hears proximity within 110 m of its camera. Admin camera toys join the same registry.
Regenerate `data/world/roles.json` (`extract.py ... roles`) and `mapgen.json`/`colliders.json`
(`extract.py ... colliders`) for the role's subroutine settings, the facility cameras and the
recontainer. See [the SCP-079 implementation report](../../docs/scp079-implementation.md) for the
confirmed wire formats, the extracted data and the remaining limitations (the overcharge timing
approximates the client-side announcement length).

Not yet: the remaining specialized item and SCP voice mechanics, the Halloween lantern in
lockers, exact Pocket Dimension exit triggers and item return, and the remaining Marshmallow
effect removal, friendly-fire and audio rules. Pickup physics and workstations are implemented,
but still need broader official-client verification. SCP-018 uses its authored radius and
recovers from an overlapping cast origin. Its long-flight trajectory still diverges from the
native capture. The round 2 sound fix avoids reporting free-fall steps as bounces
([report](../../docs/qa-network-round2.md)). The SCP-079
reward for stopping a Micro HID is implemented
on both the wind-down and death paths.
See [item implementation status](../../docs/items.md) for the working and unfinished item mechanics.

All 73 status effects from the 14.2.9 prefab now have an enum entry, holiday-gated
availability, a stable SyncList index and the native lifecycle rules (the `AllowEnabling` gate,
`MaxIntensity`, duration replacement/addition, one tick per frame, expiry and role-change reset).
The per-effect inventory and its verified parity status are in the
[effects parity matrix](../../docs/effects-full-parity-matrix.md): **45 IMPLEMENTED**, **15 PARTIAL**,
**7 MISSING** and **6 CLIENT_QA_REQUIRED**. Halloween candy activation now follows the 14.2.9
`HauntedCandy*` classes (exact weights, durations, conflicts, area damage and the Prismatic
death save); holiday-only candies do nothing outside Halloween, which is the stock config.
[Effects network parity](../../docs/effects-network-parity.md) documents SyncList indices, pulse
recipients, late join and the client QA checklist. Effects marked PARTIAL or MISSING still need
their vanilla activation paths or prefab fields that are not present in the extracted data;
CLIENT_QA_REQUIRED rows need inspection with the official client. No game client was launched
while porting them.

`forceclass` also supports all NTF and Chaos human roles (names or numeric IDs):
`NtfSpecialist` (4), `NtfSergeant` (11), `NtfCaptain` (12), `NtfPrivate` (13),
`ChaosConscript` (8), `ChaosRifleman` (18), `ChaosMarauder` (19), `ChaosRepressor` (20).
For example, use `players`, then `forceclass 1 NtfPrivate` for connection 1.
The non-playable roles work too: `Spectator`, `Overwatch` (needs the `Overwatch` permission)
and `Filmmaker`.
The primary NTF and Chaos waves and their miniwaves use spectator eligibility, faction influence, tokens and
countdowns. NTF gets a shared callsign. `/wave spawn <ntf|chaos|NtfMini|ChaosMini>` exercises the same animation and spawn path, requiring an available token.
Primary waves and miniwaves queue their CASSIE lines and translated subtitles through the
announcement queue (`CassieAnnouncementDispatcher`): one announcement plays at a time, timed
from the extracted clip durations (`data/world/cassie.json`, regenerate with
`tools/asset-extract ... cassie`), with the 2.5 s background lead-in and the 1 s / 3.1 s
post-announcement cooldown. The `cassie`, `cassie_silent` and `cassieadvanced` commands queue
too (Announcer permission); `clearcassie` drops the queue and silences the clients, and
`cassiewords [regex]` lists the clip database. Wave announcements glitch like the original
(`CassieGlitchifier`, doubled after warhead detonation); the RA commands do not. The seasonal
Christmas NTF announcement is not implemented. The holiday objects are opt-in through
`gameplay.active_holiday`: SCP-956 hunts candy carriers and scatters candy when it kills,
SCP-559 is a cake that regenerates until SCP-500 or a role change, and SCP-2536 teleports
around the map and hands out the 25 gifts in urgency order. A stock round never spawns them. Kill, damage, escape, generator and ordinary
SCP-item pickup objectives send the native completion feed; repeated collection of the same
serial cannot farm rewards. Unsupported item mechanics and SCP-914 upgrade paths remain pending.
After a primary wave, its faction has 150 seconds to unlock a miniwave by gaining 10 influence,
with two points of credit per remaining eligible spectator. Failure unlocks the opposing
miniwave. A miniwave uses 20% of the hub count, with one NTF Sergeant or Chaos Marauder and
Privates or Riflemen for the rest, and delays its faction's primary timer by 60 seconds.
The `[respawning]` section supports `ntfspawnwave_enabled`, `chaosspawnwave_enabled`,
`ntfminiwave_enabled`, `chaosminiwave_enabled` and each primary wave's `_size_percentage`
(default 0.65). Missing settings in older files use the defaults.
Class-D and scientists can escape on the surface and change faction. Eligible equipment keeps its
serial through escape if `gameplay.keep_items_after_escaping` is enabled. Supported equipment
and reserve ammo become pickups on death. Detained Class-D escape as NTF Private and detained scientists as Chaos Conscript. Their
escape rewards go to the opposing faction and do not increment the free-escape counters.
`gameplay.cuffed_escape_changes_team` controls this behavior (enabled by default).
Supported firearms can initiate custody against an enemy human holding no item or a common-tier
item that permits holstering. The server checks distance and request cooldown, drops supported
gear/ammo and synchronizes the custody list, including late joiners. Custody ends on release,
incompatible roles, disconnect, loss of the escort's last weapon or separation beyond 90 m.
Detained players cannot search for pickups. Standard door, locker and elevator interactions
are blocked unless `gameplay.allow_disarmed_interaction` is enabled. Remaining firearm action modules, effect/ability blockers and SCP-3114's inventory-role
blockers still need their respective ports (the role, its disguise, slap, strangle and dance
are ported on this branch). Only native Firearm implements IDisarmingItem; carrying a special
weapon can maintain existing custody.
The new round paths also need [graphical-client acceptance testing](../../docs/round-validation.md).

Spectators select a target through the native network message; private-and-spectator stats
follow the original `SyncedStatBase.CanReceive` rule and reach the owner and every dead
observer, not just the selected target's observer. Selecting a target sends its current health,
AHP and Hume Shield, and role changes/disconnects clear stale selections. Entering Spectator or
Overwatch also sends a full current/max snapshot of every living player's visible stats, as in
`SyncedStatMessages.OnRoleChanged`. Overwatch does not join reinforcement waves. `setspectatable` (`setspectvis`, `hidespectator`, `hidespec`) hides
players from every spectator list: the new state goes to all ready clients, is replayed to
late joiners and is forgotten when the player leaves. A player in Overwatch is shown as
`Spectator` to everyone but itself and the holders of the `GameplayData` permission
(`OverwatchRole.GetRoleForUser`). `forceclass 1 Filmmaker` gives the non-playable Filmmaker
role: `Team.Dead` with no body, health bar, spawnpoint or voice. The Film Maker camera and
keyframe tools are client-side, and the role re-sends inside the position messages
(`FpcServerPositionDistributor.SendRole`, including the spectator-count spoof) are not ported.
The `[idle]` settings reduce gameplay updates on an empty server, with native inactivity and
preauth grace periods; transport and authentication keep polling. Normal updates follow
`network.tickrate`. Unity's idle `timeScale = 0.01` is applied through the simulation clock
described under "Running the server". Rapier uses the extracted fixed timestep and caps
catch-up at four steps per gameplay update.

When the round ends, the server sends the summary and reloads the Facility over the same UDP
connection. `gameplay.auto_round_restart_time` controls the summary countdown.
`gameplay.end_round_on_one_player` enables victory checks during solo testing.

## Remote Admin

The admin panel of the game client works for players in a group of
`config_remoteadmin.txt` (online mode: a group is assigned by user id under `Members`, for
example ` - 76561198000000000@steam: owner`). The file and the other lists live in the app
folder, laid out like the official server's (`app_folder` in `[admin]`, or `-appdatapath`):

| File | What |
|---|---|
| `config/<port>/config_remoteadmin.txt` | Groups, badges, permissions, kick power, members (created with SLRusted's defaults) |
| `config/<port>/UserIdBans.txt`, `IpBans.txt` | Bans, checked at preauthentication and authentication |
| `config/<port>/mutes.txt` | Voice and intercom mutes, applied when a player authenticates |
| `config/<port>/UserIDWhitelist.txt` | Whitelist (`enable_whitelist`) |
| `config/<port>/UserIDReservedSlots.txt` | Reserved slots |
| `ServerLogs/<port>/Round <start>.txt` | Server logs (`ServerLogs`), one file per round |

What works: the panel opens for group members and lists the commands, the player list and
player info requests, the server and wave status, the admin chat, badges (shown, hidden,
`hidetag`/`showtag`, hidden badges for those allowed to see them), real user ids for admins,
the command rate limit, and the commands below with the game's texts, permissions and log lines.
Mutes silence the player's voice. God mode blocks damage, bypass mode opens every door, locker,
generator and the warhead panel and ignores door locks, noclip is toggled by the player's
noclip key once permitted.

Remote Admin commands: `ban`, `offlineban` (`oban`), `unban`, `mute`, `unmute`, `imute`,
`iunmute`, `setgroup`, `permissionsmanagement` (`pm`: `groups`, `users`, `setgroup`, `reload`,
`group info/grant/revoke/setcolor/settag/enablecover/disablecover`), `forcerole` (`fc`,
`forceclass`), `give`, `strip`, `heal`, `hp`, `kill`, `god`, `noclip`, `bypass`, `overwatch`,
`executeas` (`runas`, with the target's permissions masked by the sender's),
`setspectatable` (`setspectvis`, `hidespectator`, `hidespec`),
`bring`, `goto`, `disarm` (`da`), `release` (`free`), `giveloadout` (`sendloadout`, `giveinventory`, `grantloadout`), `customkeycard` (`ckeycard`), `setname` (`setnickname`, `setnick`), `name` (`nickname`, `nick`), `custominfo` (`customi`, `cinfo`), `scalechange` (`changescale`), `roundlock`, `lobbylock`, `roundtime`, `forcestart`, `roundrestart`,
`warhead` (`detonate`, `cancel`, `instant`, `settime`, `lock`, `enable`, `disable`, `status`),
`SERVER_EVENT`, `decontamination` (`force`, `enable`, `disable`, `status`), `overcharge`
(`flicker`, `blackout`), `danger`, `forceattachments` (`forceatt`), `intercom-reset`,
`intercom-timeout`, `icom` (`speak`),
`intercomtext` (`icomtxt`), `changecolor`, `cassie`,
`cassie_silent`, `cassieadvanced`, `clearcassie`, `cassiewords`, `maxhp` (`setmaxhealth`), `roomtp`, `ping`,
`wiki`, `deadmanswitch` (`dms`: `force`, `get`, `set`, `toggle`), `pddebug`, `cleanup`
(`blood`, `bulletholes`, `corpses`, `items`), `playerinventory` (`pinv`), `forceequip`,
`removeitem`, `pocketdimension` (`pd`), `broadcast`, `playerbroadcast`, `clearbroadcasts`,
`open`, `close`, `lock`, `unlock`, `doorslist`, `doortp`, `spawntoy`, `destroytoy`,
`sssimplementationexample` (`sssexample`),
`addcandy` (`candy`, `trickortreat`), `dummies` (`spawn`, `destroy`, `follow`, `action`),
`subscribe` (`sub`), `unsubscribe` (`unsub`), `wave list`, `wave forcepause` (`pauseforce`), `wave debug` (`get`/`gt`/`g`), `wave set` (`st`/`s`), `wave spawn`, `help`, `players`, `perm`, `hidetag`, `showtag`, `globaltag`, `nextround`,
`restartnextround`, `stopnextround` (with a redirect port), `softrestart`, `quit`, `uptime`,
`tps`, `buildinfo`, `config reload`, `srvcfg`, `contact`, `echo`, `noop`, `hello`,
`addexperience` (`addexp`, `add079exp`, `addxp`), `setexperience` (`setexp`, `set079exp`, `setxp`, `exp`). Server
console only: `seed`, `itemlist`, `rolelist`, `idle`, `args`, `roundrestart`, `givecard`, and
SLRusted's `tp <player id> <x> <y> <z>`, `decontime <offset seconds>` (the LCZ countdown offset)
and opt-in `role_trace on|off|clear|candidates|show [filter]` (local role-change diagnostic, off
by default). `role_trace candidates` reports each player's ready state and whether the player is a
wave candidate; a living role is always rejected.

Game console (`.` in the client): `help`, `groups`, `hidetag`, `showtag`, `globaltag`, `srvcfg`,
`contact`, `overwatch`.

`dummies spawn [nickname]` creates a networked player dummy; use its player ID from Remote
Admin with `forcerole <id> Scientist`, `dummies follow <id>` or `dummies destroy <id>`.
`dummies destroy all` removes every dummy. Follow requires an in-game administrator; all four
subcommands require Facility Management. The Remote Admin action panel and `dummies action`
support movement, look, jump, item equip/holster/drop, starting or cancelling supported
usable items, eating or dropping individual SCP-330 candies, and the `DummyKeyEmulator`
`InspectItem`/`Shoot`/`Zoom`/`Reload`/`WeaponAlt`/`ToggleFlashlight` actions of firearms,
the Micro-HID, Jailbird, SCP-1509, coins, keycards and the tape player. `Click`, `Hold` and
`Release` follow the original one-frame state machine, and key commands go through the same
autosync handlers as client packets. Keys are registered lazily, as in
`DummyKeyEmulator.GetAction`: a holstered item has no key listeners, so `$9` lists no weapon
keys until the dummy equips the item and the next key update polls it. A wire test decodes the
`CurItem` delta sent to an observer after `dummies action ... Equip` and checks the item type
and dummy serial. Role subroutines also register `Run`/`Sneak`/`Scp079Blackout`/`Scp079Lockdown`
keys lazily: SCP-049 call and sense, SCP-096 charge and rage cycle, SCP-106 stalk, SCP-173
tantrum and breakneck speeds, SCP-939 focus sync and amnestic cloud, SCP-1507 vocalize, and
SCP-079 blackout room, lockdown room and Tesla. These synthesize real `SubroutineMessage`s with
indices from `roles.json` and pass through the normal server handlers. `players` still prints the
original header count (dummies included) while listing only real clients. Abilities needing a
camera, target or ragdoll id and prefab-defined item actions are still not advertised; the panel
advertises only what the server can execute. Manual testing with the official client is pending;
see [the dummy audit](../../docs/dummies-audit.md).

`spawntoy list` lists the available toys. Use `spawntoy <type> [args]` in the Remote Admin
panel to place one and `destroytoy <netId>` to remove it. Both commands require Facility
Management. All 15 `AdminToyBase` prefabs spawn with their original asset ids, initial state and
poses; the server keeps their collision bodies (primitives block players even while invisible,
capybaras and targets use the extracted prefab colliders, the invisible interactable sits on a
layer players pass through), handles shooting-target buttons and hit reports, invisible
interactions and timed searches, waypoint-relative positions, parenting to any networked object
(`RpcChangeParent`), and speaker playback as Opus `AudioMessage` frames. Toy parameters are
editable through the server-specific settings examples: `sssimplementationexample`
(`sssexample`, permission Permissions Management) activates one of the six vanilla examples,
including the Primitive Spawner and Light Spawner tabs that spawn, edit and destroy toys per
user. Round restart removes every toy and its body. Regenerate `data/world/identities.json`,
`data/world/colliders.json` and `data/world/mapgen.json` with the asset extractor, and
`data/schema/schema.json` with schema-extract (it now also reads the Unity engine enums), for
the toy prefab settings, colliders, primitive meshes and SCP-079 camera IDs.

Password login: set `override_password` in `config_remoteadmin.txt` (at least 8 characters,
mixed case, with a digit or symbol, as the game requires; the console says why a password is
refused) and the panel offers a password field. A correct password gives the
`override_password_role` group (`owner` by default) until the player leaves; three wrong
passwords lock the player out until a group grants Remote Admin access. In offline mode this
is the only way into the panel, and it also sets up the player's encrypted channel
(`RpcFinishExchange`).

Under LocalAdmin the server talks the TcpConsole protocol (`-console<port>`, `-port<port>`,
`-heartbeat`, `-appdatapath`), so `LocalAdmin.exe` can start it in place of `SCPSL.exe`.

Administrative additions of the final pass: `elevator` (`lift`/`elev`/`el`/`lt`;
`list`/`lock`/`unlock`/`send`/`teleport` over the real chambers and floor doors), `setconfig` (`sc`, the five options of
14.2.9: friendly fire, player-list title, pocket-dimension exit refresh and the three spawn
protection settings), `reloadconfig`, `remoteconsole` (`rcon`/`sudo`, with the invoked alias in
the usage line, `RAUtils.FormatArguments` trailing space, and the RA config flag gating `!`;
Central Server command execution is still unsupported), `redirect`/`ridlist`, `line` (server-side
debug lines; Unity drawing is absent), `setlevel`/`addexperience`/`setexperience`, `stare`,
`096state`, `scp3114history`, the game-console `id`/`myid`, hidden `prr`, `buffer`/`bs` and
`1509` (the server's real SCP-1509 resurrection-status dump), and
`friendlyfiredetector` (`tk`/`tkd`/`teamkilldetector`/`ffd`, with the Round/Life/Window/Respawn
detectors, the explosion-after-disconnection report and the kill/kick/ban actions), and
`visualizecolliders` (`visualisecolliders`/`viscols`, toggling real visible-only primitive toys
over the current room's extracted box colliders). The `config`
parent now registers all four 14.2.9 children, and `wave` follows the original flag and value
parsing. Spawn protection is a real port: `spawn_protect_*` in the game config, the effect
granted on a role change, and damage cancelled in `deal_damage` (with `prevent_all` and the
protected shooter rule).

Not yet: SCP role abilities that need a camera, target or ragdoll id for dummies, prefab-defined dummy item actions, the actual
`Application.OpenURL` call in `config open` (the response and checks are registered), the
`externallookup fullauth` HTTP coroutine and `ip` (Central Server), the seasonal
`gift`/`tptree`, `stripdown` (reflection over live Unity objects), `audiopooldebug`, and
Unity-only crosshair/culling diagnostics. Public listing and staff global bans still require
acceptance on an approved official Central Server environment. The separate `version` command is deliberately
not registered: `version` is an alias of `buildinfo` and resolves there first. Effect, door and
wave handlers exist but still need a complete compatibility audit. The registration-level
account of all 151 top-level and 64 nested commands is in
[the full command matrix](../../docs/commands-full-parity-matrix.md),
[the command audit](../../docs/command-parity-audit.md) and
[the final 44-row report](../../docs/commands-parity-final-report.md): 186 implemented, 14 partial,
15 missing. Of the original 44 problematic rows, 15 are closed and 2 improved to partial. No
official client was launched; all client-visible effects remain `CLIENT_QA_REQUIRED`.

## Server operations

On Windows the game config defaults to `%APPDATA%/SCP Secret Laboratory/config/<port>/` for
the account running the server. `-appdatapath`, an explicit `admin.app_folder`, and the game's
`gamedir_for_configs` hoster policy can select another app folder; `-configpath` selects the
per-port config directory. The untouched full TOML generated by older versions is treated as
defaults; an edited file retains its explicit overrides and is never rewritten.

The game's own `config/<port>/config_gameplay.txt` is read under `slrusted.toml` (the TOML
sections present in the file win; the command line wins over both), with the original getter
defaults and clamps. Unknown, invalid and not-yet-ported keys are reported, never silently
accepted. `config_sharing.txt` shares bans, mutes, whitelist, reserved slots and groups
between ports. Config files are watched and hot-reloaded atomically: stamps (mtime and size)
are polled at 10 Hz, changes are debounced, and the candidate is read twice and validated
before apply, so a same-size replacement or an edit during the read is retried instead of
partially applied. Live settings (server name, slots, tickrate, friendly fire, stamina, waves,
idle, warhead, inventory limits, query permissions...) apply mid-round without regenerating
the map or breaking sessions; bind address, port, online mode, data dir and app folder need a
restart. `config reload` triggers the same path and re-stamps the files first;
`config path`/`config value` inspect it (the query password is never shown).
The principal gameplay values report their effective source and conflicts in the startup/reload
log and through `config value`; the configured map seed applies to the next map.

The Query server (`enable_query: true` in the game config) runs the encrypted remote console
on `query_bind_ip1`/`query_bind_ip2`, executes RA and console commands through the same
dispatcher with the client's `query_permissions`/`query_kick_power`, and stops with the
server. `query` lists/kicks query clients, `disconnect` drops the calling query client.
Handshake flags, `subscribe`/`unsubscribe` and disconnects all change one shared subscription
map, so `unsubscribe` stops a feed enabled at handshake and a dropped client stops receiving
lines. Console output and live logs use the same bounded query feed queue. Hot reload rebinds
the map to a restarted Query server. Server texts load `Translations/en`
(`reloadtranslations` re-reads them); the client
localizes its own UI, so network payloads are never translated server-side.

See [docs/server-operations.md](../../docs/server-operations.md) for the full precedence rules,
supported keys, reload semantics and reliability behaviour.

## Oracle plugin

```sh
dotnet build -c Release tools/oracle-plugin -p:SlManaged="$SL/SCPSL_Data/Managed"
# copy tools/oracle-plugin/bin/Release/net48/SLOracle.dll to
#   %AppData%/SCP Secret Laboratory/LabAPI/plugins/global/
# optional: SLORACLE_OUT=<dir>, SLORACLE_COLLECT=<N> (restart rounds until N maps are dumped),
#           SLORACLE_QUIT=1 (shut the server and LocalAdmin down when done)
```

Set `SLORACLE_HITBOXES=1` to record native hitbox matrices and PhysX reference rays at 60 Hz.
Run the oracle on an isolated offline copy of the 14.2.9 Dedicated Server. Save the generated
`hitbox_poses.json` under `data/oracle-hitboxes/` for differential tests. Place a copy under
`data/world/` to enable sampled locomotion and regenerate `roles.json` with `extract.py ...
identities` so the server can match the capture to each role's model prefab. Keep both files local.
On Windows, Unity switches to the executable's directory. For a separate LabAPI plugin tree,
launch the copied executable from its own installation directory with `gamedir_for_configs: true`
in `hoster_policy.txt` there.

## Tests

```sh
cargo test --workspace
```

The automated testing complex (protocol test bot, scenario runner, protocol replay, decoder
fuzzing, bounded load and the extended oracle) lives in `tools/sl-bot`, `tools/protocol-replay`,
`tools/oracle-normalize` and `fuzz`; see [docs/testing-lab.md](../../docs/testing-lab.md).

Tests that need locally generated data are skipped when it is absent:
- `mirror-proto` cross-checks every message id and RPC hash against `data/schema/schema.json`;
- `sl-mapgen` regenerates every map in `data/oracle/` and compares rooms, networked objects inside
  rooms and room connectors with what the official server produced;
- `sl-mapgen` checks structure placement (lockers, pedestals, generators, workstations) by rules
  and by per-map averages against the official server, since the game places them with an
  unseeded random generator.
- `sl-mapgen` checks item placement (floor spawnpoints with scenarios, locker and pedestal
  contents) the same way against `data/oracle-items/` (maps dumped with pickup capture).
- `sl-mapgen` compares hazards (sinkholes) exactly with `data/oracle-hazards/`, dumped with
  `sinkhole_spawn_chance: 100` so that every hazard spawnpoint spawns.

- `sl-world` compares the available item templates (type, class, category, tier, pickup prefab,
  weight) with the official server's `InventoryItemLoader`.

- `litenet` runs against the game's LiteNetLib in both directions (requires the local
  harness and `SL_MANAGED`; see [local reference vectors](../../docs/local-reference-vectors.md)),
  plus loopback tests over a simulated lossy network.

- `sl-auth` checks every preauthentication decision, and verifies signatures and request
  encoding against locally generated game reference vectors when available. These vectors are
  ignored and must not be distributed; see [local reference vectors](../../docs/local-reference-vectors.md).

- `sl-crypto` checks ECDH key agreement and AES-GCM against the game's own code in both
  directions; `sl-auth` checks player authentication with a stand-in Central Server key.
  `cargo test -p sl-auth --test auth -- --ignored` downloads the real token key from the Central
  Server and verifies it with the master key extracted from the game.

- `sl-game` generates the facility for the oracle's seed and compares every networked object of
  the rooms and connectors (asset id, position, rotation, scale, initial component state) with the
  official server.
- `sl-game` detects the HCZ `BreakableDoor` wall panels (`WallableSmallNodeRoomConnector`) against
  the collision world and compares every `_syncBitmask` with the official server's.
- `sl-game` checks that seasonal `ClutterSpawner` holder colliders are absent from a normal map.
- `sl-game` runs two players through a round start (roles, stats) and relays one's movement to
  the other; room objects' spawn transforms (StaticBaker extraction) match the oracle.
- `sl-game` opens, closes and gets denied by doors of a generated facility (distance to the
  interactable collider, animation cooldown, permissions, denial RPCs).
- `sl-game` gives a guard its loadout on round start and opens a keycard door with it.
- `sl-game` has a guard shoot a Class-D dead with the FSP-9 of its loadout and reload it.
- `sl-game` spawns the structures and locker contents of a generated facility, opens an SCP
  pedestal only with a keycard holding its permissions (unlocking its item), opens a wall medkit
  empty-handed and spawns what waits for named doors when they open.
- `sl-game` repeats a generated surface elevator ride in both directions at 24, 60 and 120 Hz.
  It checks two weapons, medkits dropped in transit, and the HE fuse and effect packet after a
  wall impact and shaft transfer.
- `sl-game` drives player motors through Gate A and LCZ elevator rides, animated floor doors,
  cabin walls and floors, a jump, two passengers, disconnect, repeated trips and a forged waypoint.
- `sl-game` builds the collision world of a generated facility: floors under the spawnpoints,
  walls around them, door panels, and SCP-173 finding teleport destinations.
- `sl-game` puts the distributor's structures and an elevator chamber body in the collision
  world and finds the surface zone at the exit through the terrain below.
- `sl-game` drains a sprinting Class-D's stamina, stops it at a wall of a generated facility with
  a position override, and deals fall damage after an 8 m fall.
- `slrusted` starts the server binary offline and joins it with a LiteNetLib client (preauth
  challenge, scene and seed, Ready/AddPlayer, spawns), then starts the round from the console
  and checks the player's role and its waypoint-relative position.
- `sl-game` runs authentication through Mirror with a stand-in Central Server key (request,
  response, encrypted greeting, rejection, timeout); `sl-auth` checks the `AuthenticationResponse`
  encoding against the game's serializer.
- `sl-game` builds the host and joining players and compares them byte for byte with the official
  server's (`data/oracle-spawns/spawns.json`), then runs a join flow through the Mirror server.
- `sl-proto` builds every networked object template (schema + `identities.json`) and compares the
  initial serialization of each component with the official server (`data/oracle-spawns/spawns.json`,
  dumped by the oracle plugin on the first map generation).
- `mirror-proto` compares its encodings (var ints, strings, arrays, nullables, vectors, batches,
  Mirror's own messages, SyncVar and `SyncList` state, component safety bytes) byte for byte with the game's Mirror.dll, using optional locally generated reference vectors.

Print the layout for a seed: `cargo run -p sl-mapgen --example layout -- <seed>`.

### Protocol audit and version diff (Python)

```sh
# coverage table of the current code against the locally extracted data
python -I tools/protocol-audit/audit.py scan --data data --out data/audit/coverage.json
python -I tools/protocol-audit/audit.py report --coverage data/audit/coverage.json --markdown docs/protocol-coverage.md
python -I tools/protocol-audit/audit.py check --coverage data/audit/coverage.json --baseline tools/protocol-audit/baseline.json

# diff two extracted exports (exit 1 = breaking protocol changes)
python -I tools/version-diff/diff.py data data/exports/new

# whole update pipeline from an installed game build (extract, hash, diff, report)
python -I tools/version-diff/update.py --game "<SCP SL Dedicated Server dir>"
python -I tools/version-diff/update.py --self-test   # synthetic fixtures, no game needed

# their test suites
python -I tools/protocol-audit/tests/test_audit.py
python -I tools/version-diff/tests/test_diff.py
python -I tools/version-diff/tests/test_cli.py
```

Statuses are static-analysis evidence; CLIENT_VERIFIED comes only from the owner-maintained
`tools/protocol-audit/client_verified.json`. See
[protocol-audit limitations](../../docs/protocol-audit-limitations.md) and the
[version upgrade workflow](../../docs/version-upgrade-workflow.md).

## Facility event settings

Regenerate `data/world/identities.json` with `extract.py ... identities` after this update:
Deadman Switch needs its prefab scenario; airlock lockdown needs its duration and cooldown.
The data remains local and is not included in the repository.

`[warhead]` accepts `dms_enabled` (true) and `dms_activation_time` (240 seconds).
`[gameplay]` accepts `auto_decon_broadcast_enabled` (false),
`auto_decon_broadcast_message` and `auto_decon_broadcast_time` (10 seconds).
The console command `decontime <seconds>` changes the controller's time offset and delays its next
announcement by one simulation second. Native phase audio is played by the client. A controller
disabled in the lobby and re-enabled after the round starts picks up its clock on the next frame,
as in `DecontaminationController.ServersideSetup`.

Airlocks react to warhead start/cancel and decontamination completion. Their server lockdown
API sends the alarm RPC, locks both leaves temporarily and restores their complementary state.
The stock LCZ airlock has no separate human alarm button, and SCP-079 has no separate airlock
lockdown ability in 14.2.9; see [the SCP-079 audit](../../docs/scp079-implementation.md).


## Facility object port: current limits

This update adds Intercom state/voice routing, workstation access and attachment requests,
Tesla detection/timing/RPC/damage handling, room light initialization/blackout APIs, and a
Coffee interaction API. Workstations and Intercom still need client acceptance tests; the
intercom mute commands (`mute`, `imute`) are ported.
Tesla exposes SCP-079/SCP-106 state hooks; those roles' complete ability pipelines are pending.
Lethal Tesla damage now waits for a validated client `TeslaHitMsg` (`u32 netId` + `u8 componentIndex`);
the server windup only starts the animation and destroys tantrums. The non-serialized CASSIE death
override is announced for SCP/last-flamingo terminations, as in the original.
Coffee has no active prefab in the current extracted map; its interaction is covered by an
original test fixture. FacilitySoundtrack and AnnouncementSource mix/play audio on clients;
their server inputs still require the remaining event integrations.

Doors synchronize damage, repair and `LOCKDOWN_2176`. Windows synchronize breakage and disable
their collider group. Blasts damage both, and bullets also damage windows.
Not yet: a locker clip is interpolated linearly between its extracted start and stop poses (not
Unity's `m_StreamedClip` curves); `m_Size` animation of a `BoxCollider` is not applied (`m_Center`
is); see [docs/interaction-collider-routing.md](../../docs/interaction-collider-routing.md).
Warhead detonation removes SCP-244a/b pickups inside elevator chambers and cancels their active searches.

Facility pits and the Nuke/Cargo elevator crush volumes apply `PitDeath` from the server's
player capsule. The effect suppresses fall damage and kills with `Crushed` on landing or
after 1.2 seconds airborne. Regenerate local `data/world/colliders.json` with
`extract.py ... colliders` to include the component metadata. The animated Chaos vehicle's
trigger remains pending. Elevator squish sends the chamber's sound RPC when the effect is applied.
Older collider exports load with a warning and need regeneration to enable PitKiller volumes.

SCP-1344 marks enemy first-person players in its detection range, including through walls.
Stalking SCP-106 is excluded, and the marker clears when no active visor tracks the target.

SCP-914 has controls, cycle timing, door and sound events, player transport, and inventory
and dropped-pickup recipes. The intake checks the pickup's Rapier colliders when available.
Changing a firearm's type returns its stored rounds separately, while a same-type result keeps
the serial and ammo and rerolls attachments. Fine and Very Fine recharge the Disruptor. Item
outputs that exceed inventory capacity spawn near the player at the exit. Armor results use
an available slot even when the player already carries armor.
The knob and start button colliders live outside the controller's own NetworkIdentity subtree
in the room prefab; the identities extractor now collects them from the parent, so activation
reaches the server and the client plays its Refining sound and chamber door animations.
SCP-106 attack dispatch can capture a player in the Pocket Dimension, and the server has exit
triggers and item-return handling. Exact trigger and return behavior and client presentation
still need comparison with the original. SCP termination CASSIE is implemented for Marshmallow
Man deaths; other death handlers still need their own announcement overrides.

Regenerate both `data/world/identities.json` (`extract.py ... identities`) and
`data/world/items.json` (`extract.py ... items`) for the new settings/recipes. Generated game
data stays local. See [STATUS.md](../../STATUS.md), section 5, for the remaining checklist.

## Round 2 worker runtime

The default server uses the legacy sequential path. The experimental worker modes use one
persistent pool for large Mirror packing batches and independent SCP-1853 linecasts. The owner
applies results and publishes network state in order. Stable physics and gameplay cadence remain
the default. Read the [architecture and metrics contract](../../docs/round-2/integration/architecture.md)
and [client QA checklist](../../docs/round-2/integration/client-qa.md) before evaluating opt-in modes.

```toml
[runtime]
mode = "bounded_hybrid" # sequential, fixed, auto, or bounded_hybrid
workers = 4             # persistent ceiling; 0 uses conservative CPU capacity
```

The runtime configuration is startup-only. The `metrics` console report includes worker
and admission counters when a worker mode is enabled. LiteNetLib limits admitted reliable
packet bytes to 8 MiB per peer and 64 MiB across the host. A peer whose required message
cannot be admitted is disconnected and the overflow counter increases.

Movement and hitbox preparation still run on the owner. Spawn pacing and variable physics
frequency require further integration. The local comparison found gains in dirty replication
and a higher idle CPU cost. Worker-assisted packing results varied by workload. See the
[benchmark report](../../docs/round-2/integration/benchmark-comparison.md) and
[remaining work](../../docs/round-2/integration/remaining-backlog.md).

## Round 2.5 runtime

The `tps` command reports completed gameplay ticks in the trailing monotonic second,
followed by the configured target rate.

The active gameplay timer follows an exact wall-clock rate grid. Each update receives its
elapsed simulation time, including time between delayed polls. IdleMode scales the
simulation clock and preserves its independent cadence. Mirror sends on the unscaled
network clock. Worker preparation uses the corresponding clock from each live caller.

Mirror reuses serialized delta buffers and message length prefixes. Late join sends the
initial scene in one ordered pass. See the [spawn publication design](../../docs/night-operation/adaptive-spawn-budget.md)
for the prerequisites to spreading that work across polls.

See the [Round 2.5 checkpoint](../../docs/round-2-5/CHECKPOINT.md) for verification status.

Worker modes can also encode movement updates per recipient and classify captured
locomotion poses. The owner prepares their inputs and applies the results in original
order. The startup-only `[runtime]` settings `positions_min_entries` and
`hitboxes_min_players` set the offload thresholds. Both default to zero, which selects
owner-thread execution. Set `packing_min_bytes` and `packing_max_bytes` to opt into
worker packing over a measured byte range. The default upper bound of zero keeps it
sequential.

The worker runtime can batch independent ceiling casts for crouching players and
visibility casts for bodies inside an HE blast with `physics_min_queries` set to a
positive threshold. It checks the physics revision and
the relevant player inputs before applying results. The owner retains the existing
movement, impulse, damage, plugin and message order.

Set `motor_min_players` to try worker execution of horizontal collision sweeps and
vertical integration for eligible motors. Zero keeps the sweep on the owner. The
owner checks the live solver input before using each result and finishes any work
the scheduler leaves on the sequential path. Runtime diagnostics report both the
completed worker work and the results the owner accepted.

Build `slrusted` with `--features rapier-parallel` and set `[runtime] rapier_workers = 2`
to try adaptive Rapier execution. A load window, per-backend timing averages and a
backoff after a slow parallel step govern backend changes. The owner supplies the
remaining frame allowance and Rapier divides it among its due steps.
Moving chambers, moving kinematics and CCD force the stable one-worker solver. Both
backends run the same fixed integration step. The server creates the bounded executors
once and reserves their CPU slots and the owner slot before allocating gameplay workers. The default
`rapier_workers = 0` keeps Rapier sequential.

For offline packing calibration, build `runtime_packing` in release and run
`python -I tools/calibrate-runtime.py PATH_TO_RUNTIME_PACKING --physical-cores 6
--output runtime-calibration.toml` on a quiet machine. The new file contains a
validated `[runtime]` fragment and measured p95/p99 results. Apply it explicitly
when deploying the server. The tool selects sequential mode if no measured range
passes its parity and latency criteria.

## Round 3 performance audit

The [Round 3 audit](../../docs/round3-performance-audit.md) maps the current gameplay phases and
records synthetic Dummy, projectile and pickup stress runs. The Windows
`tools/round3-stress-bench.py` harness runs prebuilt `runtime_session` examples on fixed
workloads. Use `runtime_session_alloc` for a separate allocation census.

Round 3 + 3.5 integration brings together the gameplay baseline, Rapier contact cleanup,
SCP-018 conservative flyby filtering, inventory/firearm scratch and active tracking, and the
network checkpoint. Compound pickup colliders remain experimental and opt-in via
`SLRUSTED_COMPOUND_PICKUPS=1`; the default uses separate colliders. See the
[Rapier](../../docs/round3-rapier-scaling.md), [projectiles](../../docs/round3-p1a-projectiles.md),
[inventory](../../docs/round3-p1c-inventory.md), and [network](../../docs/round35-network-optimization.md)
reports. [Round 4 handoff](../../docs/round4-handoff.md) records independent work boundaries;
client acceptance and network performance acceptance remain open.

## Round 5.6 gameplay candidate

See [the candidate report](../../docs/round5-6-candidate.md) for the proposed server-side changes, required `roles.json` regeneration and unresolved client parity. The archive's SCP-018 changes were rejected after a regression; the baseline implementation remains in use.

Server-side movement history keeps the final accepted pose at each update timestamp, including its
waypoint. Rescaling a moving collider now preserves its collision group state in the pickup solver.
Animated panels on moving bodies update immediately and keep their parent-relative collision pose
through a physics step.
The fixed-step pickup replay covers 60, 120 and 255 gameplay TPS. Authentication rejects a failed
key exchange when the server has prepared an ECDH key. See the
[stabilization report](../../docs/full-gameplay-physics-parity.md) for test results and client QA.

The follow-up replay uses recorded destroyed doors and checks the first projectile handoff
against the native bounce sample. Horizontal player sweeps look past walkable faces for
blocking walls. Scaled hitbox distances use world units, failed ammo drops preserve the reserve,
and role resets discard pending signal loss for the previous SCP-079 instance. Global voice and
intercom mute policies are configurable independently of global ban enforcement. See the
[Central Server audit](../../docs/central-server-gaps.md).

`slforge/tests/run-inprocess.ps1 -Nethost <path>` builds and runs the legacy managed
ABI rejection fixture. The default Rust test run reports this fixture test as ignored.

The full release workspace fixture preflight is enabled with `SLRUSTED_STRICT_FIXTURES=1`; see [fixture inventory](../../docs/alpha2-fixture-inventory.md) for its scope and prerequisites.

`protocol-replay scenario` runs offline sl-bot acceptance steps; its [scope and source comparison](../../docs/alpha2-protocol-acceptance.md) and [owner client checklist](../../docs/alpha2-owner-acceptance.md) describe what still requires client verification.

Release packaging always runs the strict fixture preflight, even with `--skip-build`. The current preflight does not certify every conditional test guard; consult the fixture inventory before release.

The two-bot restart scenario accepts either assigned playable role; round-start role selection is not determined by the map seed.
