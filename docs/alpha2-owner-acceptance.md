# Alpha 2: owner client acceptance

The owner, not the agent, operates the original SCP:SL 14.2.9 clients. Record the server Git SHA, OS, seed, time, tested build, exact steps and observed result for each case. Use private offline data generated from your own server. Do not send keys, tokens or unredacted logs.

## Preparation and startup

1. Regenerate `data/world/colliders.json` and `roles.json` with the integrated `tools/asset-extract` using your local dedicated-server 14.2.9 assets. Keep `data/` private.
2. In PowerShell from the final integration checkout, build using the documented shared target, then check identity:

   ```powershell
   $env:CARGO_TARGET_DIR = 'C:/Users/Finor/SLRusted-alpha2-validation/target'
   $env:CARGO_INCREMENTAL = '0'
   $env:CARGO_PROFILE_DEV_DEBUG = '0'
   $env:CARGO_PROFILE_TEST_DEBUG = '0'
   cargo build --locked --release -p slrusted --jobs 2
   & "$env:CARGO_TARGET_DIR/release/slrusted.exe" --version
   & "$env:CARGO_TARGET_DIR/release/slrusted.exe" -stdout --offline --bind 127.0.0.1 --port 7777 --seed 12345 --data (Resolve-Path data).Path
   ```

3. Expect an offline-mode message, generated facility and `listening on UDP 127.0.0.1:7777`. If the server warns that PitKiller or SCP-1507 metadata is missing, regenerate the named file and restart. If binding fails, select a free port; do not terminate another process without checking ownership.
4. Open an original client on the same host and use Direct Connect to `127.0.0.1:7777`. Use a second client where the case requires another observer. Offline operation does not test production Central Server authentication.

## Cases

- **Join and rejection:** connect, verify map and role load; disconnect and reconnect. Expect no duplicate objects or stale player. Record any disconnect reason and whether it occurred before or after loading.
- **Movement:** walk, sprint, crouch, jump and approach a door, wall and ledge. Expect stable movement and collision; note corrections, clipping, location and frame time.
- **Roles and replication:** change role with an authorized admin command, verify on both clients, then restart the round with `roundrestart`. Expect the new role and map state on both clients without stale objects. Do not claim a role passed if the role could not be selected.
- **Inventory and firearm:** obtain an item, select, drop and pick it up; fire a weapon at a consenting test target. Verify both displays and actual health change. Record item, range, role, damage and discrepancy.
- **SCP-1344:** equip and activate the visor, switch away, then join/reconnect the observer. Check visor state, detection and X-ray against a target behind an obstacle. Check cleanup on removal/death.
- **PitDeath and lifts:** trigger a known pit, then test Nuke/Cargo elevator crushing and audio in safe test conditions. Expect the death effect and applicable sound; record exact room and elevator phase.
- **SCP-1507 / SCP-939:** observe movement steps and associated ripple on a second client. Record timing/direction and whether audio and graphics agree.
- **Voice:** with explicit participant consent, test local proximity and intercom; record whether the intended receiver hears speech and whether it stops after disconnect. Do not attach raw voice recordings without consent.
- **SCP-018:** record the first contact and subsequent rebounds separately; later bounce divergence is already known.
- **Shutdown:** type `quit` in the server console; expect the shutdown message and normal process exit.

For each error preserve a sanitized log, SHA, map seed and reproduction steps. A missing observation is NOT TESTED. The project does not claim full vanilla parity.
