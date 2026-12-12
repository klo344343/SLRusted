# SLRusted

An experimental independent dedicated server written in Rust for **SCP: Secret Laboratory 14.2.9** (Unity 6000.0.43f1). It targets the original game client using compatible LiteNetLib transport and Mirror replication. The long-term goal is vanilla behaviour, not a claim that parity has already been achieved.

**Local client-QA candidate:** `0.1.0-alpha.4` (Windows, 120 TPS; unpublished). See [Alpha 4 release notes](docs/alpha4-release-notes.md). The published pre-release remains `alpha3-pre`.

**SCP:SL 15.0 Public Beta migration (branch `feature/scpsl-15.0-migration`):** SCP-953 late join retains the independent 11-body grapple rig across attacker disconnect. Active and terminal records share one Ready snapshot per hub. The Rapier solver uses extracted body geometry and joint settings, but its trajectory diverges from native PhysX after spawn. Phase 2 physical parity is still open. Extract the additional local rig with `tools/asset-extract/.venv/Scripts/python -I -B tools/asset-extract/grapple_rig.py "$SL/SCPSL_Data" data/world/grapple-rig-v2.json` using the 15.0 Dedicated installation. Missing rig data disables terminal snapshots and leaves active delivery enabled. Surface/elevator rework, threaded `RoleSpawnFlags` with the new `ShowIntroScreen` bit, and a server-side DrivableChaosCar relay are present. Client acceptance on an original 15.0 client is pending; see [Alpha 5 release notes](docs/alpha5-release-notes.md) and the [migration map](docs/15.0-migration-map.md). The Alpha 4 candidate above stays on 14.2.9. Regenerate local data from your own 15.0 installation (extractors changed for warhead scenarios, SCP-953 disguises, Gate A chamber panels and door-collider dedup) before testing this branch.

[Alpha 3 pre-release](https://github.com/klo344343/SLRusted/releases/tag/alpha3-pre) (private repository; access required). Windows and Linux x86_64 archives are available to authorized repository users. Not for production use; not an official Northwood Studios product or supported deployment. Public Central Server interoperability has not been established.

## What works today

| Area | Implementation and evidence |
|---|---|
| Networking | LiteNetLib, Mirror batching, spawning, ownership, observers, scene and player lifecycle; local tests and original-client connections. Untested protocol cases remain. |
| Facility and round | Seeded room layout, network objects, roles, lobby, round restart, respawn waves, escape, warhead and decontamination. Individual features vary in verification coverage. |
| Movement | Owner accepted 9/9 movement scenarios at 120 TPS on `e7695f1`; grounded skin width and LCZ door curves corrected. Not a blanket CharacterController parity claim. |
| Weapons | Automatic weapons, revolver, shotgun, SCP-127 and Particle Disruptor paths. Owner accepted Logicer and tested automatic weapons on `a9f35cd`. The final shotgun transition still needs client QA. |
| Items and SCPs | Inventory, item lifecycle, damage, effects, SCP abilities and interactions have substantial server implementations; individual paths may be partial. |
| Physics | BVH query world plus Rapier rigid bodies. Tested ragdoll cases passed on `27d49d8`; rare launches, late SCP-018 contacts and several animated colliders remain open. |
| Administration | Remote Admin, configuration initialization, lists, console, query, monitoring and managed SLForge infrastructure. See individual scope and limits. |

See [STATUS.md](STATUS.md) for the evidence-based subsystem status, [known issues](docs/alpha-known-issues.md) for current limitations, and [client QA](CLIENT_QA_REQUIRED.md) for pending acceptance. Earlier detailed reports are preserved under `docs/` and [historical README](docs/history/pre-documentation-README.md).

Ordinary inventory drops from rest with zero linear damping now match the 14.2.9 pre-contact gravity displacement without changing the fixed timestep. [Sleep/wake network transitions](docs/alpha4-pickup-sleep.md) are covered by regressions; exact sleep timing still differs between backends. SCP-018 contact-offset rounding matches the reference operation order, but late rebound trajectories remain open. For the keycard, the first measured divergence is a missing Rapier contact response on fixed step 21; matching the onset with soft CCD alone did not match the subsequent motion.

Ordinary G-throws now inherit the last motor frame's velocity, not the last two distinct positions. A stopped player no longer inherits stale sideways motion. Native camera pitch is limited to ±88°. Ordinary inventory bodies now also get the native per-body angular velocity limit (7 rad/s, raised to the throw spin) clamped before each step and sleep by the extracted kinetic-energy threshold; paired facility replays improved, but client-reported sliding still needs original-client acceptance, as does SCP-018. See the [pickup retest notes](docs/alpha4-release-notes.md#pickup-retest).

SCP-018 uses a local contact response for the Rigidbody handoff, including tangential and angular impulse. The validated prediction arithmetic is retained; [Oracle results](docs/alpha4-scp018-sphere-cast.md) still show substantial errors on some later rebound sequences.

On the Alpha 4 object-physics branch, locker panels use native Animator curves where supported; other chambers keep the existing linear fallback. Regenerate `data/world/locker_anim.json` with the `lockers` extraction target. Experimental Weapon Locker pickups follow the door, with adopted pickups revalidated and retained bodies woken on waypoint state changes. Online late join holds pickup spawns until authentication, then sends locker assignments and current per-client snapshots; original-client verification remains pending. Offline late join is not covered by this ordering. The vanilla 16-collider overlap limit and cleanup of stale pickup bindings remain to be addressed. The active pickup replication interval remains 0.25 s. Panel poses were checked against the 14.2.9 Oracle; the owner accepted Jailbird and 3-X Particle Disruptor motion at 120 TPS.

## Quick start (released binaries)

1. Download the archive for your platform and `SHA256SUMS.txt` / `release-manifest.json` from the private release.
2. Verify the archive hash and extract to a writable directory. Use `--version` to identify the executable. Do not mix builds or game data from another game version.
3. Generate private game data from your own authorized 14.2.9 installation as described below. Place `data/schema` and `data/world` next to the executable or pass `--data`.
4. Copy `slrusted.example.toml` to `slrusted.toml` if the package provides the example; otherwise create a TOML file with the explicit offline settings below.

```toml
[network]
bind = "127.0.0.1"
port = 7777
online = false
tickrate = 120

[world]
data = "data"
seed = 409001262

[central_server]
listing = false
refresh_keys = false
```

Windows (PowerShell, from the extracted directory):

```powershell
.\slrusted.exe --version
.\slrusted.exe --offline --bind 127.0.0.1 --port 7777 --tickrate 120 --seed 409001262 --config slrusted.toml --data data -appdatapath AppData
```

Linux (from the extracted directory):

```sh
./slrusted --version
./slrusted --offline --bind 127.0.0.1 --port 7777 --tickrate 120 --seed 409001262 --config slrusted.toml --data data -appdatapath AppData
```

The packaged launchers, when present, select offline mode and portable AppData. Connect an offline **14.2.9** client using Direct Connect to `127.0.0.1:7777`. Type `quit` in the server console to stop. Linux also supports SIGINT/SIGTERM. 120 TPS is the owner-tested movement setting, not a performance guarantee; the code default is 60 TPS. The source defaults are online and bind to all IPv4 interfaces, so always use the explicit offline profile for local QA.

## Build and generate private data

Requirements: pinned Rust toolchain (`rust-toolchain.toml`, 1.99.1 in the Alpha 3 archive), native compiler/linker, .NET 8 SDK and Python with UnityPy and TypeTreeGeneratorAPI for extraction. Use the existing Cargo target; do not create an additional large target for each worktree. Check disk space before building.

```sh
cargo build --locked --release -p slrusted --jobs 2
```

From the source root, Windows PowerShell example (adjust the installed game directory):

```powershell
$slData = 'C:/Program Files (x86)/Steam/steamapps/common/SCP Secret Laboratory Dedicated Server/SCPSL_Data'
dotnet run -c Release --project tools/schema-extract -- "$slData/Managed" data/schema/schema.json
python -I -m venv tools/asset-extract/.venv
$py = './tools/asset-extract/.venv/Scripts/python.exe'
& $py -I -m pip install UnityPy TypeTreeGeneratorAPI
& $py -I tools/asset-extract/extract.py $slData data/world
foreach ($set in 'lockers','seasonal','chopper','colliders','roles') {
    & $py -I tools/asset-extract/extract.py $slData data/world $set
}
```

On Linux use the virtual environment's `bin/python` and the local installation path. The full extraction includes schema/world templates, map generation, collisions, items, roles and CASSIE data. Separate extraction targets refresh specific data: `identities`, `colliders`, `chopper`, `items`, `server_roles`, `roles`, `seasonal`, `cassie`, `lockers`. Regenerate the relevant files when extractor changes require them (especially LCZ animation curves, PitKiller and SCP-1507 metadata). For detailed instructions see [installation](docs/alpha-install.md).

## Architecture

The authoritative owner thread owns gameplay state; worker jobs prepare scoped results under resource and lifecycle checks. `sl-config` defaults to the sequential runtime. Experimental runtime modes and optional Rapier parallelism are not blanket-accepted by the 120 TPS client tests.

| Path | Responsibility |
|---|---|
| `crates/slrusted` | Binary, startup, console dispatch, owner loop, timing, listing and SLForge integration |
| `crates/litenet`, `mirror-proto`, `sl-net` | UDP transport, serialization, entity world, replication |
| `crates/sl-auth`, `sl-crypto` | Preauth, signed token checks, keys, encrypted communication |
| `crates/sl-proto`, `sl-mapgen`, `sl-world` | Extracted schema, prefab templates, facility generation, item data |
| `crates/sl-game` | Session, roles, motor, weapons, damage, inventory, SCPs, facilities and voice routing |
| `crates/sl-physics` | BVH queries, collider data, Rapier dynamics and differential checks |
| `crates/sl-config`, `sl-admin`, `sl-console` | Configuration, permissions, lists and console/query |
| `crates/sl-dependencies`, `sl-worker-pool`, `sl-scheduler`, `sl-multirate` | Owner scopes, prepared work, admission, clocks |
| `crates/sl-metrics`, `sl-telemetry`, `sl-monitor`, `sl-profiling` | Monitoring, telemetry, profiling |
| `crates/sl-plugin-api`, `slforge-inprocess`, `slforge-modules`, `slforge/` | Static Rust event API, managed host and built-in module infrastructure; dynamic native loading is pending |
| `tools/schema-extract`, `tools/asset-extract`, `tools/oracle-plugin` | Private reference extraction and differential measurements |
| `tools/sl-bot`, `protocol-replay`, `oracle-normalize`, `fuzz` | Test clients, replay, normalization, decoder checks |

See [code map and evidence](docs/alpha3-code-map.md) and [technical architecture history](docs/history/pre-documentation-PLAN.md).

## Configuration and extensions

Per-port dedicated-server files and SLForge directories are created at startup. Explicit TOML keys override corresponding vanilla gameplay keys, and CLI flags take precedence. Not all original configuration defaults and behavior are identical. See [configuration](docs/vanilla-configuration.md), [server operations](docs/server-operations.md) and [SLForge installation](docs/slforge-installation.md). The optional managed host is disabled in the Alpha profile. Native out-of-tree Rust module loading, EXILED/LabAPI/Harmony compatibility are not supported Alpha features. For command details consult the [historical command reference](docs/history/pre-documentation-README.md#remote-admin), subject to current code.

## Verification

```sh
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets --jobs 2 -- -D warnings
cargo test --locked --workspace --jobs 2
```

Tests may return early without private fixtures. Use `SLRUSTED_TEST_DATA` where supported, and `SLRUSTED_STRICT_FIXTURES=1` for tests that implement that guard. Read [testing lab](docs/testing-lab.md) and [Alpha 3 validation](docs/alpha3-validation.md). A passing compilation or test suite is not equivalent to original-client acceptance. The final Alpha 3 release reports eight targeted shotgun checks, affected-package Clippy and strict Windows fixture preflight; Linux private fixture preflight and original-client acceptance were not run for that release.

## Project policy

Keep original game DLLs, decompilations, extracted game assets, private fixtures, keys/tokens, caches, captures and real configurations out of Git and distributed archives. No production Central Server tests or registration without explicit authorization. See [AGENTS.md](AGENTS.md) for development rules. Repository visibility and future licensing/distribution decisions remain with the owner; workspace package metadata is `MIT OR Apache-2.0`, not a grant of rights to game-derived material. No official endorsement is implied.

[Changelog](CHANGELOG.md) В· [Roadmap](PLAN.md) В· [Release process](docs/release-process.md) В· [Known issues](docs/alpha-known-issues.md)
