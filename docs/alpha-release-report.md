# Alpha release validation

The candidate starts from integration baseline `1e6efe0`, also saved locally
as `baseline/parity-1e6efe0`. The initial main was `2b0d15a`. The three
final physics, gameplay and security fixes are ancestors of the candidate.
The Round 4.5 runtime integration and Round 2 SLForge QA history are also
present. Earlier experimental branches and private reference materials are
preserved.

The release is `0.1.0-alpha.1`. The release manifest identifies the exact
source revision and carries the native binary and archive SHA-256 digests.
See the [release process](release-process.md) for private acceptance gates,
the [installation guide](alpha-install.md) for both platforms, and the
[original-client checklist](alpha-qa.md) for manual testing. The verified
parity baseline and its limits are in the [final parity report](final-parity-report.md).

## Status

- **IMPLEMENTED_CLIENT_QA_REQUIRED**. Gameplay remains subject to manual
  acceptance with the original 14.2.9 client.
- **PARITY_MISMATCH**. The late SCP-018 position errors remain 11.0875 m,
  0.3079 m and 7.4471 m for Oracle captures A, B and C respectively.
- **BLOCKED_EXTERNAL**. Central Server has loopback-only automated coverage.
  Official compatibility, registration and verification remain pending.
- **EXPERIMENTAL**. SLForge Stage 1 and elevated tick rates remain opt-in.
  The Alpha archives exclude managed plugins and run with the host disabled.
