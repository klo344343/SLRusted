# Contributing to SLRusted

Thank you for helping improve the independent SCP:SL server implementation. This project is in public beta; reproducibility and maintainability matter more than large, unverified changes.

## Before working on a change

- Read the [documentation index](docs/README.md) and [architecture](docs/ARCHITECTURE.md).
- Use the active `beta` branch as the base for ordinary beta fixes. Coordinate larger architectural, protocol, data or SDK changes with a maintainer first. Do not push directly to `main`, replace published tags or rewrite shared history.
- Use a complete Git checkout, the pinned Rust toolchain, and matching local game data for the target. Build with the standard workspace and locked dependencies rather than silently changing dependency versions or deleting workspace members.

## Development and testing

Start with a small, reviewable change. Run the tests relevant to the changed code using a clean, known revision. Example commands from the repository root:

```sh
cargo fmt --all -- --check
cargo test --locked -p sl-physics --lib --jobs 2
cargo test --locked -p sl-mapgen --lib --jobs 2
```

Use `--offline` when dependencies are available locally. Other changes need their relevant crate or integration tests; [Operations](docs/OPERATIONS.md#4-tests-and-fixture-policy) explains strict private fixture requirements. Do not claim a missing or ignored test passed. If using a shared Cargo cache across worktrees, verify the artifacts actually belong to the intended source.

For game parity fixes, compare to the matching vanilla Dedicated and original client where feasible. Preserve the authoritative owner thread, ordered state changes, lifecycle checks and normal server security behavior. Do not add a blanket approximation for one unverified symptom. For performance claims, include the workload, hardware, setup and comparable baseline; do not extrapolate a single TPS number.

## Pull requests

Open a PR targeting `beta` unless a maintainer requests a different branch. Include:

- What changed and why; a linked issue if applicable.
- Exact source/game version and platform tested.
- Tests actually run (with counts and any ignored, failed or blocked cases).
- Whether data must be regenerated, a configuration changes, or plugin ABI compatibility is affected.
- Remaining limitations and manual verification needed.

Keep unrelated refactors separate. No generated game payloads, private keys, credentials, original game files, personal logs, crash reports containing secrets, or local configuration in commits. Use ordinary test fixtures and describe expected versus observed behavior. Keep sensitive security reproduction material out of public issues and PRs; see [Security](SECURITY.md).

## Project conduct and licensing

Be respectful, constructive and willing to accept evidence that contradicts an assumption. Do not harass contributors, publish another person's private information, or use the project to interfere with other servers.

Contributions to GPL-covered parts of SLRusted are submitted under GPL-3.0-only with the additional permission in [PLUGIN-EXCEPTION.md](PLUGIN-EXCEPTION.md); contributions to the MIT-covered public SDK and starter templates are submitted under MIT. By submitting a contribution under these terms, you confirm that you have the right to grant the applicable license and additional permission. This policy applies to new contributions; it does not retroactively alter earlier grants or override third-party license notices. Preserve existing copyrights and notices. If your contribution has different licensing requirements, discuss them with the maintainers before submission.

See [LICENSE](LICENSE), [SDK licensing](docs/SLFORGE-SDK-LICENSE.md), and the [distribution license notice](tools/release/assets/LICENSE-NOTICE.txt). Do not introduce third-party materials without necessary rights.
