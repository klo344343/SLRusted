# Night 07-scp-b report

Worktree: `night/07-scp-group-b` at `103520a5b217072f5c304801994ccc02b63dd9d6`.
Date: 2026-11-30.

## Scope

Source-backed gaps in SCP-173, SCP-939, SCP-079 and SCP-3114. No game assets,
decompiled C#, schema dumps or credentials are included in this change. No game
client or public server was launched.

## Game evidence (14.2.9 local source, not committed)

- `Scp173TeleportAbility.cs`: `GlassDestroyRadius = 0.8f` (line 38); after
  `ServerBlink`, non-breakneck teleports `OverlapSphereNonAlloc(_fpcModule.Position, 0.8f, ...)`
  and call `BreakableWindow.Damage(component.health, ...)` (lines 233–244).
- `Scp939AmnesticCloudInstance.cs`: `OnStay` requires the overall cooldown and
  checks a per-player `_individualCooldown` (line 260). `PauseAll()` disables
  `AmnesiaVision` for every affected player and triggers `_overallCooldown`
  (lines 280–291). `OnAnyPlayerDamaged` triggers a per-attacker cooldown and
  clears only that attacker's amnesia (lines 382–395); it is subscribed
  independently of the damaged-effect condition (line 573).
- `Scp079ScannerSequence.cs`: `TotalCountdownTime = 20f` (line 34) and
  `ScannedEffectDuration = 7.5f` (line 40). `WriteRpc` writes the countdown as
  a single byte, `20`, for both no-results and successful scans (lines 210, 221).
  The serialized `Scp079ScannerTracker._scannedEffectDuration` is not read by
  the sequence.
- `Scp3114History.cs`: `ResetObject()` clears the live history and unsubscribes
  from status changes (lines 174–179). The round-wide `RoundOverallHistory` is
  static and survives individual instances.

## Changes

### SCP-173

- `crates/sl-game/src/scp173.rs`
  - Added `GLASS_DESTROY_RADIUS = 0.8` and a distinct
    `Action::BreakWindowsNear { position, radius }`, emitted after a normal
    blink and skipped while Breakneck Speeds is active. Keeping a separate
    action avoids changing SCP-106 teleports.
- `crates/sl-game/src/windows.rs`
  - Added shared `BreakableWindows::damage_near`, which damages every unbroken
    window whose centre is inside the radius and reuses `apply_damage_by` for
    health, `IsBroken`, last attacker and collider cleanup.
- `crates/sl-game/src/session.rs`
  - Handles `BreakWindowsNear` through the shared window helper, deriving the
    SCP attacker flag from the action owner's role.

### SCP-939

- `crates/sl-game/src/scp939.rs`
  - Cloud state now has `pause_until` (overall) and `individual_until`
    (per-attacker) deadlines.
  - `PauseAll` clears every affected player and triggers the overall pause for
    the extracted prefab duration; `OnStay` respects both deadlines, so a hit
    on the owner suppresses only that attacker while the cloud keeps affecting
    everyone else.
  - `on_damaged` now takes the attacker connection and applies the
    attacker-specific clear before the damaged-effect's lethal/cooldown guards,
    matching the independent `OnAnyPlayerDamaged` subscription.
- `crates/sl-game/src/session/scp939.rs`
  - Passes the damage attacker into `Scp939::on_damaged` and handles the new
    `Action::ClearAmnesia` by disabling the effect for the named target only.
- `crates/sl-game/tests/scp939.rs`
  - Integration test checks that damaging the cloud owner clears the attacker's
    `AmnesiaVision` through the real session effect path.

### SCP-079

- `crates/sl-game/src/scp079/mod.rs`
  - Added `SCAN_COUNTDOWN = 20.0` and `SCANNED_EFFECT_DURATION = 7.5` from
    `Scp079ScannerSequence`; removed the misleading serialized
    `scanner_scanned_duration` parameter field. Scanner scan-time sync and both
    scan RPC payloads now write `SCAN_COUNTDOWN as u8`, and successful scans
    grant the effect for `SCANNED_EFFECT_DURATION`.

### SCP-3114

- `crates/sl-game/src/session.rs`
  - Disconnect now calls `scp3114_history.forget(conn)`, dropping the live
    connection-to-instance mapping while retaining the round-wide history, as
    in `Scp3114History.ResetObject`.

## Tests added

Unit tests in `crates/sl-game/src/scp173.rs`, `windows.rs`, `scp939.rs`,
`scp079/mod.rs` and `session.rs`:

- `blink_breaks_nearby_glass_but_breakneck_does_not`
- `damage_near_only_hits_windows_inside_the_radius`
- `pause_all_clears_every_affected_player_for_the_prefab_duration`
- `damaging_the_cloud_owner_pauses_only_the_attacker`
- `damaging_the_cloud_owner_clears_the_attackers_amnesia`
- `a_hit_on_the_cloud_owner_pauses_the_attacker_even_during_the_damaged_cooldown`
- `scanner_uses_the_sequence_constants_not_the_tracker_serialization`
- `scp3114_history_mapping_is_forgotten_on_disconnect`

Integration test in `crates/sl-game/tests/scp939.rs`:

- `damaging_the_cloud_owner_clears_the_attackers_amnesia` (skips cleanly when
  `data/` is absent or `roles.json` predates the cloud instance).

## Validation

All validation used `tools/run-locked.ps1` with the shared target directory and
two build jobs. Free space on `D:` was 230.6 GiB at the start of validation,
above the 50 GiB stop threshold.

- `cargo fmt --all -- --check`: passed (rechecked after the final test edit).
- `cargo clippy -p sl-game --lib --tests -- -D warnings`: passed (rechecked
  after the final test edit).
- `cargo test -p sl-game --lib --tests`: passed. The library suite reported
  `running 532 tests` and `531 passed; 0 failed; 1 ignored`; every integration
  suite passed, including `tests/scp939.rs` with 12 passed tests. The touched
  SCP-173 test was additionally re-run after the last test-only edit and passed.
- Full workspace clippy/test commands are owned by the coordinating night run;
  no result is claimed here.

Earlier `sl-game` runs found and fixed two test/compile issues: a moved
`Option<&mut PhysicsWorld>` in `damage_near` and an incorrect landing-position
assertion in the SCP-173 glass test. One intermediate run failed with
`error[E0063]: missing fields pry_anim_duration and pry_block_mask in
initializer of DoorData`; this came from stale artifacts in the shared target
directory, not from the current source. Force-rebuilding local `sl-proto`
resolved it before the final results above.

## Risks and follow-up

- No client compatibility claim is made: the owner still needs to validate the
  new SCP-173 window damage and SCP-939 attacker pause with the real client.
- The SCP-079 behavior is driven by sequence constants, not the serialized
  tracker field; a future data refresh should not reintroduce that field as an
  override.
- The `SubroutineMessage.target` field is trust-zone metadata only for
  sender-owned SCP-939 commands; it was not changed.
- No shared README, PLAN or STATUS file was modified; this report is scoped to
  this worktree.
