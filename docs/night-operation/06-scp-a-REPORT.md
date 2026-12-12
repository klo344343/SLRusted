# Night operation 06-scp-a report

Baseline: `103520a5b217072f5c304801994ccc02b63dd9d6`. Work stayed in this worktree only.
This change implements the confirmed SCP-096 PryGate gap found while auditing the current
server against the read-only 14.2.9 sources and dedicated-server assets. No game client, real
public server, external account, main branch, auth/global config, push, merge or rebase was
used.

## Audit result

- **SCP-096 PryGate:** missing end to end. The command was not handled, no `PryableDoor`
  state was exposed to the command validator, no pry RPC was sent, and the gate-kill sphere
  did not exist. This is the slice implemented here.
- **SCP-049 chase theme:** client-side presentation only in the 14.2.9 data. No missing
  server-side gameplay rule was identified, so nothing was changed.
- **SCP-049-2 growl:** the 14.2.9 prefab entry is empty. There is no server-side action to
  mirror, so nothing was changed.
- **SCP-106:** `ATLAS_BASE_COST = 0.15` was already applied in the baseline. Pocket-item
  lifecycle remains a secondary candidate and was not touched in this focused change.

Original C# was read for facts and then translated into original Rust. No decompiled source,
extracted asset, schema, archive, credential or proprietary text is included in this commit.

## Implemented behavior

### Data and templates

- `tools/asset-extract/identities.py` now reads `PryableDoor._blockPryingMask` and
  `PryableDoor._pryAnimDuration` into `DoorData`.
- `crates/sl-proto/src/templates.rs` carries `pry_block_mask` and `pry_anim_duration`.
- `data/world/identities.json` was regenerated locally from the dedicated-server assets with:

  ```text
  & "D:/SLRusted-night/temp/06-scp-a/asset-venv/Scripts/python" -I tools/asset-extract/extract.py "D:/SCP Secret Laboratory Dedicated Server/SCPSL_Data" data/world identities
  ```

  The extractor reported `8 scene objects, 273 prefabs, 350 behaviours, 631 nested in other
  prefabs` and `typetree failures {}`. Regenerated door values are
  `pry_block_mask = 0 | 64` and
  `pry_anim_duration = 0.0 | 2.0 | 2.5999999046325684`.
  `data/` stays git-ignored and is not committed, but **must be regenerated** when this
  extractor change is applied to another checkout.

### Door side

`crates/sl-game/src/doors.rs` now exposes:

- `PryableGate`, a server snapshot of a live `PryableDoor`: net id, behaviour index, position,
  `TargetState`, `GetExactState()`, and whether `TryPryGate` would currently accept it.
- Strict `WriteNetworkBehaviour` payload parsing: null references, wrong behaviour indices,
  non-pryable doors and trailing bytes are refused.
- `can_pry_gate`: rejects matching `_blockPryingMask` locks and any active pry/animation
  cooldown, matching `AllowInteracting(null, 0)`.
- `try_pry_gate`: sends `RpcPryGate`, starts the pry cooldown from `_pryAnimDuration`, and
  marks the door as being pried.
- Snapshot helpers used by the session, which cannot own `Doors` directly.

`DoorOp::PryGate` is queued through the existing `pending_door_ops` path and flushed with the
Mirror server handle. It is deferred by `flush_map_door_ops` along with SCP-079 interactions
because it needs that handle.

### SCP-096 side

`crates/sl-game/src/scp096.rs` now implements `Scp096PrygateAbility.ServerProcessCmd` and
`Update`:

- Requires `Enraged`, not already `PryingGate`, a non-null and exactly matching door
  reference, a closed and stationary gate, and distance squared `<= 8.12`.
- Malformed payloads with trailing bytes return a read error and are refused.
- Acceptance queues the validated `PryGate` action; the door's own `TryPryGate` still has to
  accept it. The cached snapshot entry is consumed on acceptance, so two SCP-096s cannot pry
  the same gate on one frame.
- `confirm_pry_gate` enters `PRYING_GATE` for exactly `2.0` s, uses normal speed, clears the
  per-pry hit set, and sends the pry RPC naming the gate.
- While prying, a `0.2` m sphere at `door.position + Vector3.up * 1.5` damages each enemy
  human in that sphere once for `200` damage with `scp096_attack::GATE_KILL`, emits a
  hitmarker, respects the solid-object linecast from the camera, and clears the state after
  two seconds.
- `Session::sync_door_physics` refreshes the gate snapshot cache every gameplay frame, and
  `session/scp096.rs` resolves the command payload through that cache.

## Tests

Added unit tests in the affected modules:

- `pry_gate_respects_the_block_mask_and_cooldown` — `crates/sl-game/src/doors.rs`.
- `pryable_gate_validates_the_network_behaviour_reference` — `crates/sl-game/src/doors.rs`.
- `pry_gate_requires_an_enraged_closed_and_nearby_gate` — `crates/sl-game/src/scp096.rs`.
- `a_confirmed_pry_gate_hits_each_enemy_once_and_ends_after_two_seconds` —
  `crates/sl-game/src/scp096.rs`.
- `pry_gate_snapshot_and_queued_door_op` — `crates/sl-game/src/session.rs`.

Each test covers a rule that was previously missing. All checks were run through
`tools/run-locked.ps1` with `-TargetDirectory D:/SLRusted-night/shared-target -BuildJobs 2`:

- `cargo fmt --all` — passed.
- `cargo clippy --workspace --all-targets -- -D warnings` — clean, no warnings.
- `cargo test -p sl-game --lib pry` — 5 passed, 0 failed.
- `cargo test --workspace` — all suites passed.

The workspace run had no data-skip lines because the extracted `data/` files were present.
The only ignored tests were `live_central_server_token_key` and
`systems::benchmark::registry_and_pure_computation_cost`. Free space on `D:` was checked
before build batches; temporary venv, logs and build artifacts stayed on `D:`.

## Scope

Changed files are limited to the PryGate implementation, its tests, the two example
`DoorData` initializers, the extractor/template fields, and this report. Shared `README.md`,
`PLAN.md` and `STATUS.md` were intentionally left untouched. SCP-106 pocket-item lifecycle
and the client-only/empty audio candidates remain explicitly out of scope for this commit.
