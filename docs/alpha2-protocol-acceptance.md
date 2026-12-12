# Alpha 2 protocol and offline acceptance notes

## Scope

`protocol-replay scenario` runs a real `sl-bot` scenario against a local offline SLRusted process and produces a structured step report. It is an interactive scenario runner, not a byte-for-byte network replay and not an original SCP:SL client. The supplied `offline-control-regression.toml` exercises bot join, FPC packet transmission at its current position, role assignment, item give/drop, disconnect/reconnect, connectivity and decoder checks. Its FPC step sends a movement update; it does not demonstrate a walking trajectory or original-client movement simulation. Failed steps are reported and return a nonzero exit code. The older `record` mode retains only allowlisted sanitized control messages, and replay checks local decoding, not comparison against an official server.

Example from the repository root with locally extracted private data and a matching prebuilt server:

```powershell
$env:CARGO_TARGET_DIR = 'C:/Users/Finor/SLRusted-alpha2-validation/target'
$env:CARGO_INCREMENTAL = '0'
$env:CARGO_PROFILE_DEV_DEBUG = '0'
$env:CARGO_PROFILE_TEST_DEBUG = '0'
cargo run --locked -p protocol-replay --jobs 2 -- scenario --data (Resolve-Path data).Path --binary (Resolve-Path target/release/slrusted.exe).Path --out AppData/development/offline-control-report.json tools/sl-bot/scenarios/offline-control-regression.toml
```

The report is private test output, not proof of client rendering, audio, production authentication, or full protocol compatibility.

## Focused 14.2.8 / 14.2.9 source review

The locally provided source tree labelled 14.2.8 and the decompiled installed 14.2.9 dedicated-server assemblies were inspected without adding derived game source to this repository. `FpcSyncData` in both sources reads a state/flag byte, then optional relative position, then optional horizontal and vertical 16-bit rotations; the Rust `SyncData::read` and `write` follow that ordering. This is a source comparison of field order and flags, not a complete cross-version packet or timing proof.

`RoundRestartMessageReaderWriter` in both sources writes the restart type first; fast restart ends there, full and redirect restart have additional conditional fields before the time offset. Rust's restart behavior and the bot's restart scenario remain covered by existing tests, but no original-client packet capture was used to verify every branch or event ordering. Existing local 14.2.9 interop vectors and the harness provide separate checks for selected Mirror, auth and transport cases; they do not prove complete 14.2.8 compatibility. Inventory packets, reconnect timing and all role state transitions were not exhaustively compared between versions.

`two-bot-reconnect-restarts.toml` connects two bots concurrently, reconnects one, then performs two round restarts and checks connectivity, stale objects and duplicate spawns. It does not measure observer position updates or prove cleanup of every server-side state. The bot does not currently decode `FpcPositionMessage` into observed per-player coordinates, and the scenario engine does not assert pickup transfer between two players by the same serial. Those requested checks are BLOCKED until an observer and serial-aware assertions are available. No live transport delay or packet loss was injected in this scenario; replay loss/jitter is simulated, not a network-condition test.

The two-bot scenario waits for a playable role on each connection. It does not assume the first bot is ClassD: role selection at round start can assign that bot an SCP. This scenario does not test FPC movement.
