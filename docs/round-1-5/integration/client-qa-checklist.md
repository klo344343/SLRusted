# Client QA checklist — pending

The owner runs the official client. Do not start this checklist as acceptance until the
open safety findings in `source-review.md` are resolved and the build is identified by commit.
Record the server and client versions, commit, data generation version, seed, configuration,
logs and expected/observed behavior for each case. Capture no key material.

- Connect two clients, join a round and verify mutual visibility and current health; disconnect
  and reconnect one player, checking that old state and handles are not reused.
- Open, close, obstruct, damage and repair doors, including rotating and sliding panels; check
  collision and visual state during motion and after a round restart.
- Activate Tesla gates and generators; observe timers and updates on both existing and late
  clients. Transfer, drop and pick up radios and firearms across a role change.
- Exercise elevators and thrown objects near thin geometry; compare hits and collision behavior
  against the official server using the same scenario and seed where possible.
- Join and leave while objects spawn and despawn, change ownership where supported, and restart
  the round. Check that observers see current state without stale or missing updates.
- Verify configuration reload with same-size and same-timestamp edits, a partial write and CLI
  overrides; confirm invalid input retains the active configuration.
- After SLForge safety fixes, load, reload and unload the fixture; exercise callbacks, reconnect,
  stale handles and graceful shutdown/restart. Record whether each expected event occurred once.
- Repeat a representative scenario with profiling compiled out, compiled in but inactive, and
  active. Preserve dropped-sample counts and do not equate retained percentiles with complete data.

No client scenario above has been executed as part of this integration checkpoint.
