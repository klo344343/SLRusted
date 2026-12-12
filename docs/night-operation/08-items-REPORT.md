# 08-items night report — SCP item parity (2026-11-30)

## 1. Scope and commits

- Branch: `night/08-scp-items`.
- Baseline before work: `103520a5b217072f5c304801994ccc02b63dd9d6`.
- Implementation commit: `bbcb82e2843128fb7a23313c903661f4708fa5d6`
  (`Reset SCP-127 tier records across owners`).
- Working tree was clean before the implementation and again before this report was added.
- Audited item mechanics: SCP-127, SCP-018 and SCP-244. Only SCP-127 needed a server-side change.

The report record deliberately contains no extracted game data, decompiled source, archives or
credentials. It names original types and methods only as evidence.

## 2. Changed files in the implementation commit

| File | Purpose |
|---|---|
| `crates/sl-game/src/firearms/scp127.rs` | Added `State::forget_owner`; made the stats RPC helper reusable; reduced the owner-death hook to voice-only. |
| `crates/sl-game/src/firearms/mod.rs` | Added `Firearms::scp127_on_player_died`; disconnect cleanup now drops tier records too. |
| `crates/sl-game/src/session.rs` | Calls the new death-wide SCP-127 cleanup once per victim. |
| `crates/sl-game/tests/scp127.rs` | Updated the death test and added regressions for transferred guns and disconnect. |
| `README.md` | Documented the new SCP-127 tier-record behavior. |
| `STATUS.md` | Marked the cleanup as implemented. |
| `PLAN.md` | Recorded the 30.11.2026 SCP-127 parity note in Russian. |

`docs/night-operation/08-items-REPORT.md` is the only file in the following report-only commit.

## 3. Implemented behavior

### SCP-127

- `Scp127TierManagerModule.OnAnyPlayerDied` parity: on a player's death, every SCP-127
  instance is scanned. Each record belonging to that player is removed, including guns they
  owned earlier but no longer hold. One Tier1/0 stats RPC is emitted per record that actually
  existed.
- A gun currently held by the victim is still handled by the existing equipped-weapon path;
  the new session hook covers all remaining instances without duplicating the voice line.
- A transferred gun keeps the surviving owner's tier intact; only the dead player's record is
  removed.
- Disconnect parity (`OnPlayerRemoved`): the departing player's tier record is dropped from
  every instance, together with the existing voice/friend cleanup. No stats RPC is sent on
  disconnect, matching the original.
- `on_owner_dying` now only emits the owner's death voice line. Tier reset and its RPC moved to
  the single all-instances death path, eliminating duplicated RPCs for a held gun.

No role logic, damage ownership rules or other agents' scopes were changed.

### SCP-018

Audited `Scp018Projectile.cs` against `crates/sl-game/src/grenades/scp018.rs`. Activation,
bounce RPCs, client prediction, flyby handling and detonation are already ported. No code change
was necessary in this night.

### SCP-244

Audited `Scp244Lid.cs` against `crates/sl-game/src/scp244.rs`. The original lid effect is
client-local transform/audio/rigidbody behavior; no matching server-side mechanic is required.
No code change was necessary in this night.

## 4. Evidence

- Original SCP-127 cleanup: `Scp127TierManagerModule.OnAnyPlayerDied` and `OnPlayerRemoved`
  (14.2.9 source under `D:/SCP14/SCPSL-Unity/Assets/Scripts/Assembly-CSharp/...`).
- SCP-127 prefab fields and the voice/tier subcomponents were read from the extracted
  `data/world/items.json`; no extractor change was needed.
- SCP-018 audit source: `Scp018Projectile.cs`.
- SCP-244 audit source: `Scp244Lid.cs`.
- No schema change, no generated data committed and no official client launch.

## 5. Verification

All build and test commands went through `tools/run-locked.ps1` with
`-TargetDirectory D:/SLRusted-night/shared-target -BuildJobs 2`, so they shared the night
serialization mutex with other agents.

| Check | Result |
|---|---|
| `cargo fmt --all -- --check` (locked) | Passed. |
| `cargo clippy --workspace --all-targets -- -D warnings` (locked) | Passed with no warnings. |
| `cargo test -p sl-game --test scp127` (locked) | 13 passed, 0 failed. |
| `cargo test --workspace --no-fail-fast` (locked) | 1807 passed, 0 failed, 2 ignored. |
| `git diff --check` | Passed. |

`data/world/items.json` was present, so the data-backed SCP-127 tests did not take their
documented early-return path. The two ignored workspace tests were unchanged by this work.

An earlier clippy run failed because the shared target contained a stale `DoorData` artifact;
refreshing the mtime of `crates/sl-proto/src/templates.rs` forced a clean rebuild and the final
locked run passed. A first `cargo fmt` attempt timed out behind another agent's mutex; formatting
was applied manually and the final locked `--check` passed.

## 6. Risks, blockers and dependencies

- No blockers remain for the server-side branch.
- Client acceptance is still required for SCP-127 voice playback and subtitles, SCP-018 exact
  trajectory and audio, and SCP-244 visual/audio behavior. These are QA items for the owner;
  this night did not launch the official client.
- Validation depends on the extracted `data/world/items.json`; tests skip cleanly when it is
  missing. Regeneration was not required.
- The shared target must continue to be used via `tools/run-locked.ps1` while night agents work
  concurrently; independent benchmarks were not run.

## 7. Next steps

1. Owner-side client QA with the official 14.2.9 client: SCP-127 voice lines and subtitles,
   SCP-018 bounce trajectory/flyby audio, SCP-244 lid presentation.
2. Integrate `night/08-scp-items` with the other night branches when their owners are ready.
   No merge, rebase or push was performed in this night.
3. If client QA finds a mismatch, capture it in `CLIENT_QA_REQUIRED.md` and open a focused fix
   rather than changing unrelated item systems.
