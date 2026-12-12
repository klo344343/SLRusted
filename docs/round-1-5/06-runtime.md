# Round 1.5 — Agent 06: Runtime Zero Waste

Branch: `opt/round15-06-runtime`. Scope: transport receive-loop correctness, config reload
race, one justified gameplay scratch reuse. No tick rate, protocol, scheduler or ECS changes.

## Transport: bounded receive work with deterministic regressions

`UdpHost::poll` keeps `Limits::max_receive_per_poll` (default 4096, `0` = unlimited) as the
single guard. `WouldBlock` ends the drain without consuming a slot; a successful datagram,
`ConnectionReset` and `Interrupted` each consume one. Reaching the cap still runs
`Host::update` and `flush`, so timers and outgoing datagrams (including ACKs) keep making
progress. Other socket errors still propagate before update/flush.

Datagram I/O is injectable behind `DatagramIo`, so unit tests control the exact ordering of
`ConnectionReset`, `WouldBlock`, `Interrupted`, hard errors and datagrams without UDP timing.
`UdpHost::receive_stats()` exposes local counters and receive-loop timing; it is independent of
`sl_metrics`. It does **not** report how many datagrams remain in the kernel and does not prove
a tick deadline: `max_receive_per_poll` is a work bound, not a kernel-buffer loss guarantee.

Tests:

- `crates/litenet/src/udp.rs`: reset consumes a slot but preserves update/flush; `WouldBlock`
  does not consume budget; repeated `Interrupted` calls are bounded; hard error aborts before
  update/flush; a five-datagram burst is split 2/2/1 across polls and every reply is flushed.
- `crates/litenet/tests/receive_budget.rs`: virtual-time two-host network with a capped server
  delivery layer. One test covers an eight-message reliable-ordered burst under cap 2,
  ACK delivery to the sender, one deliberately dropped datagram followed by retransmission,
  and an 80 KiB fragmented reliable message under the same backlog.

## Config: no half-written or same-size-replaced candidate

The main loop continues to sample file identity only at 10 Hz (`PollGate`), with the existing
400 ms debounce. Each sample is now `SourceStamp { modified, len }`; length closes the gap where
a same-size rewrite changes only the content. When `Watcher::due` fires,
`load_candidate_if_stable`:

1. re-checks the stamps, returning `StableLoad::Changed` without reading if they moved;
2. reads each file twice with stamps around both reads and compares the bytes;
3. parses the resulting in-memory snapshot and validates the merged settings;
4. re-checks stamps and bytes, returning `Changed` if the file moved during parsing.

`Changed` refreshes the stamps and re-notes the watcher, so the debounce starts over. Parse and
validation failures keep the running configuration. The CLI override pass, `configure_app_folder`,
official `-port`/`-appdatapath` overrides and `config reload` handling remain in the main loop
in their original order; `config reload` now re-stamps first so a same-size rewrite cannot be
missed by the throttled poll.

Tests in `crates/sl-config/src/reload.rs`: stable snapshot loads; same-size replacement with a
forced new mtime is rejected; a deterministic edit between the stable read and parsing is
detected even when the stamp does not change.

## Gameplay: rebuilt serial-owner scratch

`Inventories::update_with_contexts` previously rescanned every player inventory once per radio
and once per firearm serial. It now rebuilds `update_owner: HashMap<u16, ConnectionId>` once per
update from the current inventories and uses it in both passes. The map is deliberately **not**
cached across ticks: items can be added, dropped, transferred or replaced by a role change, and
an invalidated cache would be a correctness bug. `clear()` reuses the peak capacity instead of
shrinking it on empty ticks. This is an algorithmic change, not a measured speedup; no
performance claim is made without isolated benchmark runs.

Unit test: `update_rebuilds_the_serial_owner_index_after_item_moves` verifies add/remove/transfer
invalidation and retained capacity.

## Validation

Recorded results of commands actually run in this checkout are listed here. No comparative
benchmark was run concurrently with other agents' builds.

- `cargo fmt --all`: done (no output); re-run after the final code edits.
- `cargo test -p litenet -p sl-config`: PASS — 15 unit, 2 interop, 11 limits, 5 loopback and 1
  `receive_budget` test for `litenet`; 38 unit tests for `sl-config`. Two test bugs were found
  and fixed during the run: a fake-event ordering assumption and a burst that merged into one
  datagram and therefore never hit the cap. A stable-load test also exposed a missing-file
  regression in the snapshot helper (absent optional gameplay file was classified as “changed”);
  fixed and re-run green.
- `cargo test -p sl-game inventory`: PASS — 8 unit tests plus the affected integration filters
  (`ammo_drops`, `loadout_commands`, `scp3114`); the unrelated suites were filtered by name.
- `cargo clippy --workspace --all-targets -- -D warnings`: PASS, no warnings. The first run
  found a large `StableLoad` variant and `unwrap_or_else` constructing a default; `Candidate`
  is now boxed and the YAML fallback uses an explicit `match`, preserving `YamlConfig::new()`.
- `cargo check --workspace --all-targets`: PASS.
- `cargo test --workspace`: PASS — all crate, integration and doc tests, including
  `server_ops::config_hot_reload_during_an_active_round` and
  `configpath_and_cli_overrides_survive_reload`. A missing `mut` in the in-memory config path
  was caught by the focused run and fixed before these final runs.

## Client QA scenarios (for the owner; the game client was not launched)

1. Join with two clients, restart/round-cycle, and exchange radios and firearms (including
   drops and role changes). Check that radio battery drains and firearm visuals follow the
   current holder.
2. From a separate shell, create a UDP burst of connection requests/resets toward the server
   port, then immediately join normally. The server must stay responsive; a later poll must
   service the remainder. Do not interpret a full kernel queue as a guarantee.
3. Atomically replace `slrusted.toml` and `config_gameplay.txt` with same-size files, then edit
   one in place mid-write. Live settings should change once after the debounce; a truncated
   file must leave the running settings intact. Repeat with `--port`, `--data` and CLI flags
   present: overrides must survive reload. `config reload` must work without a mtime change.
4. Observe `UdpHost::receive_stats()` through a diagnostic build during 1 and 2: resets and
   interrupted calls consume budget, `WouldBlock` does not, and update/flush continue while a
   backlog exists.

## Benchmark commands (isolated, sequential, after all builds finish)

```sh
./tools/run-locked.ps1 -Executable cargo -CommandArguments @('run','--release','-p','sl-config','--example','config_poll_bench','--','20000') -TargetDirectory 'D:\SLRusted-round15\06-runtime\target' -BuildJobs 4
./tools/run-locked.ps1 -Executable cargo -CommandArguments @('run','--release','-p','sl-game','--example','session_bench','--','--players','40','--ticks','1200') -TargetDirectory 'D:\SLRusted-round15\06-runtime\target' -BuildJobs 4
```

Use identical binaries, data and arguments for baseline and candidate, alternate order, and run
at least five measured runs. `config_poll_bench` measures only the gated stat helper; it does
not exercise `load_candidate_if_stable`. `session_bench` uses simulated players and excludes
UDP transport, so neither command alone proves a client-visible improvement.
