# Validation results

This is an integration report, not client acceptance. The server and bot use locally extracted,
untracked data; game assets, keys, and oracle dumps are not included in this report.

| Check | Result |
| --- | --- |
| `cargo fmt --all -- --check` | Passed after the SLForge ownership change. |
| `cargo clippy --workspace --all-targets -- -D warnings` | Passed after the SLForge ownership change. |
| `cargo test --workspace` | 1,489 passed, 1 explicitly ignored, 0 failed, across 180 test binaries/doc suites on the integrated production code including the profiling session fix. |
| `cargo test -p slrusted --bin slrusted` | 9 passed after the derive; the optional real-CLR restart test was also run separately with its fixture enabled. |
| Real CLR fixture | Production host, plugin lifecycle and real event bus passed with the freshly rebuilt managed assembly. The Rust runtime additionally completed 20 start/shutdown cycles, verifying that host references and tokens are released. |
| Release server/bot smoke | Passed with a real CLR fixture, two offline connections, reload/unload/load, service calls, wrong-thread rejection, stale player/object handles, and graceful shutdown. This run predates the profiling session fix, which is compiled out in the default server build. Separate repeated server launches also passed. |
| `cargo test --workspace --features profiling` | 1,510 passed, 1 explicitly ignored, 0 failed across 180 test binaries/doc suites. |
| `cargo test --workspace --features sl-physics/rapier-parallel` | 1,491 passed, 1 explicitly ignored, 0 failed across 180 test binaries/doc suites. |
| `cargo test --workspace --features profiling,sl-physics/rapier-parallel` | 1,512 passed, 1 explicitly ignored, 0 failed across 180 test binaries/doc suites. |
| Release server and profiling Session example | Both built successfully after the profiling session fix. |

The ignored test is `live_central_server_token_key`, which contacts the real Central Server.
Tests may also return early when extracted data or fixture environment variables are missing;
the standard test runner counts these as passed, so an exact conditional-skip total is not
available from these logs. The workspace runs did not configure the managed fixture, while the
dedicated CLR tests did. The reconnect smoke used distinct connection IDs; identical-ID reuse is
covered by a unit regression rather than that smoke. No original game client was launched.

The MTU 11 and zero-MTU regressions failed before their fixes and passed afterward. The
offset-center rotating-panel regression also failed before its fix. Profiling thread-churn and
nesting limit regressions reproduce the previously unbounded behavior. A separate reproducer also
showed that a second session formerly included the first session's records while claiming complete
results; new tests cover refusal until drain, open spans, worker-thread shutdown, and report
completeness. A leaked span can block later collection sessions, as documented in
`remaining-backlog.md`.
