# sl-bot and scenarios

`tools/sl-bot` is a protocol-level test client for SLRusted plus a scenario engine and a bounded
load driver. It speaks the game's LiteNetLib/Mirror protocol using the workspace libraries
(`litenet`, `mirror-proto`, `sl-proto`, `sl-game`), so it exercises the same wire paths a real
client does — without rendering, client physics or animation.

## Modes

```sh
sl-bot run    --data DIR [--binary PATH] [--report DIR] SCENARIO.toml...
sl-bot join   --data DIR [--seed N] [--nick NAME] [--seconds N] [--server ADDR]
sl-bot load   --data DIR [--clients N] [--seconds N] [--seed N] [--churn] [--restart] [--metrics] [--report DIR]
sl-bot load   --data DIR --profile smoke|stress [--report DIR]
sl-bot load   --data DIR --clients N --voice-speakers N --distinct-loopback --seconds N [--report DIR]
```

- **run** starts a private offline server per scenario (fixed seed, temp config and app folder),
  executes the steps, writes a JSON report, and asks the private server to quit. If it does
  not exit, the process and its temporary directory are left for the owner to inspect.
  When waiting for one bot or a server-log entry, it continues polling the other bots.
- **join** connects one bot and prints its state; useful for manual probing.
- **load** joins N clients, starts the round, then holds a steady-state window with optional
  reconnect churn (`--churn`), role cycling and round restarts (`--restart`).
- `--profile smoke` selects 2 bots and 6 seconds; `--profile stress` selects 10 bots,
  45 seconds, reconnects and restarts. Both enable metrics. `--clients` and `--seconds`
  can override the profile defaults. These profiles are explicit commands, not normal tests.
- `--voice-speakers` selects a lobby-only synthetic voice test: up to N clients send numbered
  opaque 64-byte frames at approximately 10 Hz. Each bot records at most 16,384 distinct frames;
  the report includes expected/received, missing, unexpected, duplicate and overflow counts after
  a two-second drain. Long or high-speaker runs can exceed the bound and fail explicitly. This
  does not measure microphone capture, codec, Unity playback, radio or proximity voice. It cannot
  be combined with churn or restart, and accepts at most 200 clients and 60 seconds.

## What the bot does

- Preauthentication challenge, then the real connect request (offline mode).
- Mirror handshake: Scene + Seed → Ready + AddPlayer; re-readies after a fast restart.
- Decodes Spawn/Despawn/EntityState against the extracted schema (SyncVars, SyncLists, the
  always-present list delta mask, RagdollData), tracks role sync, stats (HP/AHP/HS/stamina),
  inventory (`TargetRefreshItems`), search promises and SSS packs.
- Sends the supported client messages: nickname, FPC movement, select/drop/confirm-acquisition,
  door/locker/elevator interaction (`CmdServerInteract`), search requests, SSS responses,
  spectate target, and the offline RA password login (sets up the encrypted channel).
- Records a ring of the last network events for failure snapshots; `capture` retains only
  sanitized allowlisted control messages for protocol-replay, never raw batches.

## Authentication note

The bot joins through the server's **offline mode** and, when a scenario needs Remote Admin
permissions, through the game's **offline RA password login** (`override_password` in
`config_remoteadmin.txt`, set by `[server] ra_password`). Both are the server's supported
local-testing mechanisms. This is **not** production authentication and never talks to the
Central Server.

## Scenario format

TOML. Top level: `name`, `seed` (default 12345), `timeout` (whole-scenario seconds), optional
`[server]` (`slots`, `settings` extra TOML, `ra_password`). Then `[[steps]]`, each with `do`
(the action), optional `bot` (index, default 0), `timeout`, `retry` (transient waits only), and
action parameters.

### Actions

| Action | Parameters | Effect |
|---|---|---|
| `join` / `late_join` | `nick` | Connect a bot, complete the handshake, set nick |
| `reconnect` | `nick` | Drop and rejoin the bot |
| `disconnect` | | Drop the bot |
| `console` | `line` | Send a console line (`/...` = Remote Admin) |
| `wait_log` | `contains` | Wait for a server log substring |
| `sleep` | `seconds` | Wait, polling bots |
| `clear_events` | | Clear connected bots' event rings before an observation window |
| `forceclass` | `role` | `/forceclass` and wait for the role sync |
| `wait_role` | `role` | Wait until the bot's role matches |
| `tp` | `x,y,z` | Console teleport, wait for the position override |
| `tp_to_object` | `net_id` | Teleport next to a spawned object |
| `interact` | `net_id`, `collider` | `CmdServerInteract` |
| `open_door` | | Find the nearest door, teleport to its button, open it, wait for TargetState |
| `give` | `item` | `/give` and wait for the item in inventory |
| `select` / `drop` | `item`, `throw` | Select / drop an inventory item |
| `pickup` | | Teleport to the nearest floor pickup and collect it via the search protocol |
| `effect` | `name`, `intensity`, `duration` | `/effect` |
| `kill` | | `/kill`, wait for spectator |
| `spectate` | `target_bot` | Select a spectating target |
| `restart` / `wait_restarted` | | `roundrestart` / wait for the fresh scene + player |
| `ra_login` | `password` | Offline RA password login |
| `sss_example` | `index` | Activate an SSS example |
| `sss_respond_null` | `label` | Answer a plaintext setting with null (the SSS regression) |
| `fpc` | `state` | Send an FPC movement message |
| `assert` | `check`, ... | See below |

### Assertions (`do = "assert"`)

`connected`, `role` (`role`), `health`/`hume_shield`/`hume_shield_max`/`stamina`
(`op` = eq/lt/le/gt/ge, `value`), `seed` (`value`), `inventory_has`/`inventory_lacks` (`item`),
`door_open` (`net_id`, `open`), `last_opened_door_state_matches` (`reference_bot`, default 0),
`object_exists`/`object_gone` (`net_id`), `objects_min` (`value`),
`no_undecodable`, `event_seen` (`kind`), `no_stale_objects`, `no_duplicate_spawns`,
`no_duplicate_spawns_all`, `all_connected_unique` (`value` = expected client count),
`rpc_only_to` (`bot` = expected recipient, `component` = script name, `signature` = RPC
signature). The RPC assertion matches the recipient's player net ID, component index and
function hash; it requires at least two connected bots and fails when an event ring may have
overflowed. Use `clear_events`, trigger the RPC, then poll all bots for a defined interval
before asserting. This observes that interval only and does not establish privacy of every RPC.
The duplicate check records a repeated spawn for an id still present in the same bot's view;
reuse after a despawn is allowed. A repeated spawn is a diagnostic observation that may need
protocol review. The stale-object check uses local scene generations, not numeric net-id order;
it cannot identify a delayed old packet that arrives after the next scene starts.

Item names are the game's `ItemType` members (`Medkit`, `KeycardGuard`, `GunFSP9`, ...) or numbers.
Role names use `sl_game::roles::parse_role` (`ClassD`, `Scp939`, `NtfPrivate`, ...).

## Bundled scenarios

| File | Covers |
|---|---|
| `join-and-role.toml` | Join, seed, object count, round start, Class-D role, health |
| `door-damage-restart.toml` | Door open, ticking damage, death→spectator, round restart, no stale state |
| `sss-null-plaintext.toml` | SSS null plaintext acquisition (the General Error regression) |
| `scp-roles-door-damage.toml` | 049-2/939/106 role changes, door interaction, damage |
| `pickup-drop.toml` | Floor pickup via search, give/drop inventory consistency |
| `late-join-reconnect.toml` | Late join mid-round, reconnect, world snapshot |
| `multi-client-join.toml` | 1, 2, 5, and 10 active clients; polling during later joins; duplicate-spawn checks |
| `repeated-restart.toml` | Three consecutive scene restarts and generation checks |
| `target-rpc-recipient.toml` | One inventory TargetRPC reaches its owner and no other connected bot in the observation window |

With the local 14.2.9 extraction on 2026-11-27, `join-and-role`, `multi-client-join`,
`late-join-reconnect`, `repeated-restart`, `door-damage-restart` and `pickup-drop` passed
against a freshly built private offline server. `target-rpc-recipient` also passed with two
bots in a separate local run. This does not establish Unity-client behavior.
Scenario deadlines use wall-clock time and the OS scheduler; they are not a virtual clock.
The null plaintext response check fails if the bot disconnects during the observation window.
A data-dependent regression test exercises long role/log waits with two clients and checks this
disconnect handling. It skips unless `SLRUSTED_TEST_DATA` points to a private extraction:

```powershell
cargo build --release -p slrusted
$env:SLRUSTED_TEST_DATA = "D:/path/to/private/data"
cargo test -p sl-bot --lib waiting_for_one_bot_keeps_other_clients_alive_with_local_data
Remove-Item Env:SLRUSTED_TEST_DATA
```

## Reports

`--report DIR` writes `<scenario>.json`: per-step ok/attempts/duration, and on failure the failing
step, executed action names and recent event kinds. Step parameters, event contents and server
logs are omitted to avoid recording passwords and personal data; keep scenario names synthetic.
Load runs write `load-<N>.json` with joins/reconnects/restarts/role changes,
alive count, object growth and any unexpected disconnects.

`--metrics` enables the private server's built-in loopback-only metrics endpoint for that run.
The report records samples of active Mirror connections (excluding the host), player count
(including the server host), object count, resident
memory when available, transport queue, incomplete fragment assemblies, connection and error counters, plus counts of spawn,
destroy, RPC and undecodable messages observed by the bots. It records the time until the
active network connection gauge returns to the pre-join baseline after disconnection, up to 10 seconds; a null
value means recovery was not observed. The game tick and frame p50/p95/p99 are **upper bounds
of histogram buckets**, calculated from snapshots at the beginning and end of the load window.
They are omitted when snapshots are inconsistent or no samples were recorded. Samples are
bounded to the most recent 4096; the report counts discarded samples. `role_change_requests`
counts console requests, not confirmed role changes. The report does not prove memory is leak
free or measure Unity clients.

On 2026-11-27 a five-minute local run with five bots completed 35 reconnects and 20 round
restarts without bot poll/decode errors. Among 11,756 game-tick samples, the p50/p95/p99
bucket upper bounds were 2.048/8.192/46.336 ms. Resident memory rose from about 171 MiB at
load start to 210 MiB at load end; the player gauge recovered in 241 ms. This one run is not
long enough to establish a leak or prove its absence, and it does not isolate the cause of
latency during the window with frequent restarts.

`load` accepts `--runtime-mode sequential|fixed|auto|bounded_hybrid`, `--runtime-workers N`,
`--rapier-workers N` and `--physics-min-queries N` to configure the private test server.
`--settle-seconds N` services all clients for up to 60 seconds after joins and before the
measured load window. The selected values are recorded in the JSON report. These options do not
enable server Cargo features; build the requested server variant explicitly.
The lobby-voice fixture sets a long lobby countdown and fails if the round nevertheless starts:
`PreGameLobby` voice is not valid after that transition. The report's `voice.round_started`
distinguishes a fixture transition from transport loss. Connection recovery uses the active UDP
connection gauge rather than the player gauge, which includes the local host.

The requested duration covers the active window after all joins. A reconnect or restart begun
within it gets up to 20 or 30 seconds respectively to finish; startup, joins, recovery and
graceful shutdown add bounded time. Keep reports under `target/`, and avoid running long soak
profiles during normal `cargo test`.

## Environment

- `SLBOT_DECODE_TRACE=1` — verbose decoder tracing on the bot.
- `SLRUSTED_SSS_TRACE=1` — forwarded to the server for SSS tracing.
- `SLBOT_KEEP_SERVER_DIR=1` — keep the temp server folder for inspection.
