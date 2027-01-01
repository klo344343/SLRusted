# Synthetic high-speed character movement reference

These fixtures test ordinary movement and landing only. They use no game scene, combat target, game asset, live server, or external network. The Rust integration test uses normal in-memory `Session` focus and movement input with admitted local role/template data. It does not change any production policy or collision behavior.

## Native reference

Copy `Cct939FlightParity.cs` and `Cct939CornerParity.cs` to `Assets/Editor` in a clean Unity 6000.4.11f1 project without game assets. Run each in a fresh output directory with two job workers and no game process required, e.g.:

```powershell
& $UnityExe -batchmode -nographics -noUpm -quit -job-worker-count 2 `
  -projectPath $CleanProject -executeMethod Cct939CornerParity.RunBatch `
  -parityOutput $FreshOutput -logFile $FreshLog
```

The preceding flight reference uses `Cct939FlightParity.RunBatch`. Existing verified CSV `cct939-flight-native.csv` has 15 cases ×100 frames and may be reused with SHA256 `E3571302F1B6C1DCA7D5DA8E290E058F9268AC4CC547D8A0F7990421B8FD469C`. It has 60Hz source movement samples; do not generate or interpolate extra client samples. The new corner reference `cct939-corner-native.csv` must contain six cases ×100 frames, all landing against an ordinary L-junction (box+box or segmented mesh+box), at three authored pitch levels. Wait for exit 0 and `unity-status.txt` `COMPLETE` before consuming each output. No native run has yet been performed for the added corner reference.

## Rust integration

The existing direct 60Hz flight fixture remains unchanged. The two added explicit ignored tests require local admitted PB2 data plus the corresponding native CSV; missing files fail rather than silently skip.

```powershell
$env:SLRUSTED_TEST_DATA = $AdmittedPB2Data
$env:SLRUSTED_CCT939_NATIVE = $ExistingNativeFlightCsv
cargo test --locked --offline --jobs 2 -p sl-game --test scp939_wall_movement `
    pb2_scp939_ordinary_flight_at_high_and_variable_owner_cadence -- --ignored --nocapture
$env:SLRUSTED_CCT939_CORNER_NATIVE = $FreshNativeCornerCsv
cargo test --locked --offline --jobs 2 -p sl-game --test scp939_wall_movement `
    pb2_scp939_ordinary_flight_lands_at_box_and_mixed_wall_corners -- --ignored --nocapture
```

High-cadence test: 14 independent replays at fixed 190Hz and a bounded 4.8–6.6ms variable owner frame sequence, using the existing 60Hz ordinary Unity positions. Corner test: six 60Hz independent replays of the two L-junction layouts. Each requires actual takeoff and landing, no authoritative position correction, no penetration beyond controller skinWidth plus 5mm fixture tolerance, flight duration and absolute landing phase difference at most 50ms, and final horizontal difference at most 0.35m after ordinary stable follow samples. These are explicit regression tolerances only, not modifications to movement acceptance. Per-case diagnostics also report maximum horizontal/vertical position differences versus the latest received sample.

Do not treat an unexecuted fixture or a mismatched native data set as PASS. The new tests are source-only until the native corner reference and Rust selectors are executed on the intended revision. A synthetic pass does not replace original-client QA.
