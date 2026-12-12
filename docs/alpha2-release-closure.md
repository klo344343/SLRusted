# Alpha 2 release closure

## Size and build profile

The earlier Alpha 2 infrastructure manifest identifies an 18,787,328-byte Windows binary inside an 8,333,341-byte ZIP. The integration candidate's Windows binary was 18,804,736 bytes and its ZIP 8,347,496 bytes. The approximate 8 MB figure therefore matches the compressed archive; the available earlier executable was already about 18 MB. Linux was 23,384,136 bytes before integration and 23,406,456 bytes afterward. These are size observations, not a feature-by-feature attribution.

The workspace has no release profile overrides; Cargo's standard release defaults apply. No explicit LTO, stripping, debug information, codegen unit, or feature changes appear in the workspace manifest, lockfile, or server manifest between the earlier and integrated commits. Both manifests identify the same Rust compiler version. The 17,408-byte Windows increase accompanies gameplay and physics code changes; exact symbol attribution has not been measured. No functionality has been removed to reduce size.

## Optional fixtures

Some tests return early and are still reported as passed by Cargo. The checks include data-dependent gameplay, schema and Oracle tests; `mirror-proto/tests/game_mirror.rs` and `sl-auth/tests/auth.rs` use private Mirror vectors; `sl-auth/tests/preauth.rs` uses game authentication vectors and the game harness; `litenet/tests/interop.rs` and `sl-crypto/tests/game_channel.rs` use the harness; `sl-bot/tests/load.rs` requires extracted data and a release binary; the bot scenario unit test also requires `SLRUSTED_TEST_DATA`; and managed SLForge tests require host, nethost and fixture paths. The original workspace logs did not expose every early return. The locally available extracted data, Oracle, Mirror and auth vectors and built harness were used in targeted checks. Absence of an optional fixture is not evidence that the associated behavior passed.

The explicitly ignored live Central Server test was not run. The managed legacy ABI rejection test must be run separately with its real fixture. Original client acceptance remains open. See the integration report for prior full-workspace and scenario results.
