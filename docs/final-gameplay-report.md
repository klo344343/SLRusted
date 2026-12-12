# Final gameplay workstream

Baseline: `e76294cd0553ecc04c4711416cd491f269579736`, branch `fix/final-gameplay`.
This report distinguishes server-side evidence from client acceptance; it does not assert full
14.2.9 parity.

| Mechanic | Evidence and status | Remaining verification |
| --- | --- | --- |
| SCP-939 | Footstep and pickup-contact handlers encode the respective 14.2.9 subroutine payloads, apply distance and visibility rules, and address the owner and observers. Pickup contacts have the per-owner rate limit. A network test checks recording without consent, grant, confirmation and revocation. | Physics exposes movement/contact samples in its separate workstream, but this branch does not consume them. Actual animation phase, footstep ranges, item collision sound ranges, reconnect and live voice playback require end-to-end verification. |
| SCP-3114 | The disguise, reveal and late-join tests pass. Repeated selection and rejection after reveal are covered. Active pickup searches are invalidated on reveal and role change. | All item-use paths, reconnect and live presentation require additional checks. |
| SCP-106 | Existing attack, capture, decay, spawn and exit-position tests pass. Exit preserves a carried medkit and clears corrosion; decay drops the same serial and clears PocketCorroding. | Verify other carried and dropped item lifecycles, reconnect and both exit paths with clients. |
| SCP-079 | Tesla activation now requires an accepted ability action; failed gate activation restores the prior ability state. Tests check the gate RPC during cooldown and energy on an inactive gate. Existing camera, door, blackout, lockdown and late-join tests pass. | Complete ability, lost-signal, queued-action and reconnect coverage remains open. |
| SCP-244 | Existing fog visibility tests pass; fog activation and decay are covered by an additional transition test. | Cloud effects, overlapping clouds, pickup and destruction transitions need complete end-to-end and client checks. |
| SCP-914 | Existing cycle, restart, upgrade and state-transfer tests pass. Rough processing of an inventory SCP-2176 now takes the shatter path. | Complete rare recipes, mixed item groups, cancellation and repeated-cycle verification remain open. |
| Firearms | Existing firearm and revolver/shotgun integration suites pass. | Compare owner, observer and late-join animation, inspection, attachments and interrupt sequences with the client. |
| Elevators | Existing pickup and grenade transport tests pass. | Panel locking, concurrent lock reasons, network snapshots and visible panel state need further verification. |
| LCZ | Existing start, override, resume, SyncVar and broadcast tests pass. Reset's last-known-zone rule was checked against `DecontaminationController` in 14.2.9. | Check gas presentation, sound and recipient behavior with clients, including reconnect. |
| Other gameplay | Existing workspace checks exercise additional systems. | A complete role, ability, item and effect audit has not been established. |

The two sound entry points accept actual sound events, not arbitrary movement updates. Physics
commit `818b0b52f65e0750cefb711f9b2e15359518e2f3` publishes movement and pickup contacts in a
separate branch. The client model's animation phase and landing rules are needed to turn movement
into footsteps. The current local `items.json` contains empty `_soundsOverVelocity` arrays; an
unknown sound range must not be invented. No extracted game data is committed.

## Manual client acceptance

- With SCP-939, an enemy, an ally and a spectator watching 939, generate footsteps and item
  collisions inside and outside the measured sound range. Check that the owner and observer see
  the correct ripple, the ally produces no enemy footstep ripple, and no old ripple is replayed
  after a role change or reconnect. Repeat with invisibility and surface ripples.
- Grant and revoke voice recording consent, kill an eligible recently attacked human, play and
  stop the recording at a Mimic Point, then change roles and reconnect. Verify which clients hear
  the recording and that revoked recordings disappear.
- Observe firearm draw, reload, inspection, attachment changes and interruptions as owner,
  spectator and late joiner. Compare animation and ammunition state after each transition.
- Observe an elevator panel under simultaneous independent locks, join late, reconnect, remove
  each lock, and check its indication against actual interaction. In LCZ force, disable and resume
  decontamination while players and spectators are inside and outside; compare gas, sound,
  subtitles and damage with the official server.

## Validation and release

The focused SCP-939, SCP-3114, SCP-106, SCP-079, firearms, revolver/shotgun, LCZ and elevator
integration suites passed, including the added pocket, spectator, consent and interrupted-search
cases. The `sl-game` library suite passed 580 tests with one ignored, including the added SCP-244
and SCP-914 cases. The first full workspace run stopped in `sl-bot`: its local scenario requires
`target/release/slrusted.exe`, which had not yet been built. Repeat after the release build. Strict
Clippy and the release binary hash must also be recorded against the final revision.
