# Alpha 2 integration report

Integration source: `5eaea43df93526c4d370036b101fa3c365e56808`, based on `ba4ef08`. The earlier validation below describes the integration source before release closure; see the closure notes for the final commit and additional checks. No release has been published.

## Merges

- Gameplay `e6bb74c`: includes `e6b509d`, `956e3b8`, `1fb4a83`, `3d2933a`, `cc747de`, and `e6bb74c`.
- Physics `3ad3037`: includes `f7e16c3`, `fed3f09`, and the recorded contact investigation. Initial SCP-018 contact bias and the grounded-to-floating motor transition are retained.
- README was the only textual merge conflict; both branches' notes were retained. No bulk conflict strategy was used. Merge commits are `f3376c3` and `9fefab8`; `5eaea43` removes merge markers mistakenly left in the merge commit.
- The final diagnostic sphere cast completed, but the physics task ended with a system error. Its measured normal discrepancy remains unresolved; private Oracle files remain in the physics worktree.

## Private data

The integrated extractor regenerated `data/world/colliders.json` and `roles.json`, as well as companion elevator and chopper data, from the local 14.2.9 dedicated server. A second clean extraction produced byte-identical collider and role files. The collider file has 31 PitKiller trigger entries, including the Nuke and Cargo elevator chamber squishers. Flamingo relocation parameters are present. The data are private and excluded from the artifacts. Ubuntu uses a separate updated private copy and links to the existing Oracle fixtures. Existing Windows data and Oracle captures were preserved. Users must regenerate at least `colliders.json` and `roles.json` with this extractor; the server diagnoses missing PitKiller metadata.

## Validation

- Windows: `cargo fmt --all -- --check`, `git diff --check`, strict workspace Clippy, workspace tests: 2085 reported passed, 0 failed, 4 ignored. Three sl-bot tests initially returned early because a release binary or data environment was not provided; each was rerun successfully with integrated data and the exact release binary. Other tests may also conditionally skip missing external fixtures; reported Cargo counts alone do not prove every optional fixture ran.
- Linux: strict workspace Clippy and workspace tests: 2083 reported passed, 0 failed, 4 ignored. The initial run failed because the shared target was not linked at the test's expected release path. The full retry passed with the integrated release and Oracle data. Optional fixture availability must still be considered when interpreting Cargo counts.
- Both platforms: all six private sl-bot scenarios passed with freshly built server and bot; the offline 101-room map and clean shutdown passed from unpacked archives. Linux archive was stopped with SIGTERM.
- Linux acceptance passed native configuration, BOM/CRLF, config sharing, managed fixture load/order and shutdown. Prior fixture binaries were reused; they were not rebuilt from this integration checkout. Client acceptance remains outstanding.
- Windows and Linux release binaries identify the integration commit. Archive verification checked contents and hashes after extraction. The local bundle was verified with `git bundle verify`.

## Remaining limitations

Late SCP-018 bounces and normal calculations, dynamic Chaos vehicle trigger, remaining SCP-939 discrepancies, SCP-106/SCP-244/SCP-914/SCP-079 edge cases, RA dummies, seasonal mechanics, animation hitboxes, client acceptance of SCP-1344/PitDeath/SCP-1507, and native Rust SLForge modules remain open. No original game client was launched. No live Central Server was contacted.

## Release closure

The server now warns when any base SCP-1507 role lacks its relocation metadata. A regression covers old, current, and incomplete role exports. Regenerate `roles.json` with the integrated roles extractor. Windows managed acceptance and fixture checks are recorded in the accompanying release-closure report. The previously reported workspace and scenario results apply to the integration source before this diagnostic-only change.
