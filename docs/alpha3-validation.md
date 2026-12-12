# Alpha 3 validation record

Target: SCP:SL 14.2.9. Historical results are attributed to the owner and the release report, not rerun by this documentation review. All listed owner movement/weapon checks used 120 TPS; do not extend results to other builds or untested cases.

## Owner acceptance

| Revision | Scenario | Result |
|---|---|---|
| `a201005` | CASSIE and tested SCP-049 ragdoll | PASS (recorded scenarios) |
| `618bca7` | SCP-939, inventory, SCP-330 and Logicer | PASS (recorded scenarios) |
| `e7695f1` | Feet/floor, walking/sprint, three SCP-207, turns, narrow passages, running door interaction, moving leaves, jump/landing, stairs/lifts | 9/9 PASS; occasional inaccuracies without reliable reproduction |
| `27d49d8` | SCP-127 locker voice, animations and chambering | PASS |
| `27d49d8` | Shotgun 14/16 and pump | PASS |
| `27d49d8` | Logicer ordinary reload with trigger held | PASS |
| `27d49d8` | Stationary/moving ragdolls, including Logicer kill | PASS in tested cases |
| `27d49d8` | Interrupted shotgun reload; Logicer empty reload | FAIL reported subsequently |
| `a9f35cd` | Logicer empty reload/fire, empty reload with trigger held, partial reload | 3/3 PASS |
| `a9f35cd` | Other tested automatic weapons, held trigger during reload | PASS; individual weapon list not recorded |
| `a9f35cd` | Shotgun empty interruption, partial interruption, full empty reload, 14/16 | 4/4 marked FAIL; owner described remaining animation timing issues, including single-shell insertion |
| `7e1afb4` | Latest shotgun Animator transition | NOT TESTED with original client |

## Server and package validation

- `27d49d8`: reported targeted SCP-127, pickup, shotgun and ragdoll checks and affected-package Clippy. The earlier SCP-127 change passed 20 targeted tests with private fixtures.
- `a9f35cd`: reported 48 related weapon/SCP-127 tests; the two new weapon regressions failed before the fixes and passed afterward.
- `7e1afb4`: release report states eight targeted shotgun tests, affected-package Clippy and strict Windows fixture preflight passed. Native Linux build on GitHub Actions Ubuntu 24.04; no Linux private fixture preflight or original-client acceptance for this build.
- The release report states the uploaded archives and checksums were compared. Both local release archives were extracted from the supplied RAR and independently hashed in this documentation review; their archive and internal binary SHA-256 values match the aggregate manifest (four matches). The Windows ZIP CRC check returned no error. The Linux binary is ELF x86-64, dynamically linked; its maximum referenced GLIBC symbol version is 2.35, and its dynamic dependencies include libgcc_s, libm and libc. This verifies the supplied local artifact bytes, not a fresh download from GitHub or build provenance. The source snapshot has no usable full Git object database.

## Published artifacts

Version `0.1.0-alpha.3`, tag `alpha3-pre`, commit `7e1afb464649c222f914185b19240b11d277fd4d`.

| Asset | Bytes | SHA-256 |
|---|---:|---|
| `SLRusted-alpha3-windows-x86_64.zip` | 8618903 | `f6bfa10ad1e01af6f964ac4c97f4b3014699637e89ec54c9bca68da2dbae8a91` |
| `SLRusted-alpha3-linux-x86_64.tar.gz` | 8603231 | `1fb32ab3445c2643f7cd4fbdb1b9762906bec2fcd4121495df2a5cd4b892e1f6` |

Binary SHA-256 (from the aggregate manifest):

- Windows: `8cc8f7427d1b954e5a23839b7eed3f407a7262a0b1f8ec838569f223a74d5da6`
- Linux: `0d1386a2f811e4a6e148ad83a46621c8a253a9f8939e643c97589e7be3a707e7`

Source: `AppData/release/alpha3-7e1afb4/RELEASE-NOTES.md`, `release-manifest.json`, `SHA256SUMS.txt` in the supplied archive and owner acceptance messages. These are provenance records, not signed attestations. A hash comparison against a trusted expected value checks integrity; it does not prove that a binary was compiled from a particular commit.

## Next validation

See [current client QA](../CLIENT_QA_REQUIRED.md). Use one fixed SHA per test run and record the actual binary hash, OS, data generation, seed and TPS. Preserve previous results without relabeling them as final-build results.
