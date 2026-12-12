# Round 2 verification

Rust candidate `9a44fa170599229f446d24c8e107a863e22f47e5`. Baseline
`8543b9b3852277b30321ed0a0b20803c8413e80c`. All Cargo builds used `tools/run-locked.ps1`
with isolated targets and no more than four build jobs.

| Check | Result |
| --- | --- |
| Locked workspace check after subsystem import | Passed before wiring the opt-in runtime. |
| Strict targeted Clippy | Passed on the wired runtime and touched crates. |
| Initial full workspace tests | 1,771 passed, 1 failed, 2 ignored. The worker scope could return before an accepted job released its running permit. The completion now retires the scope counter after the permit, with RAII on rejected submissions. |
| Worker tests after the fix | 46 passed including two compile-fail tests. The shutdown, nested scope, queue, contention and panic tests passed. |
| Final full workspace tests | 1,772 passed, 0 failed, 2 ignored across 200 suites and doctest groups. |
| Final formatting and strict Clippy | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `git diff --check` passed. |
| Default, profiling, Rapier-parallel and combined features | Workspace all-targets checks passed. The feature-specific physics library run passed 63 tests. The candidate retains the existing experimental Rapier backend. |
| Release build | Passed from a fresh isolated target. The preliminary copied-cache build selected an old Mirror artifact and was discarded. The measured executables come from the fresh build. |
| Real CLR | Built the current host and fixture in Release and used .NET 8.0.25 with the real nethost. The initial full pass exercised the managed event bus, ABI 2, exception handling, foreign-thread rejection and 20 Rust host restart/shutdown cycles. |
| Release smoke | Passed on loopback with `runtime.mode = "bounded_hybrid"`, an offline Rust bot, plugin reload/unload/load and graceful exit. An earlier smoke invocation used an absolute plugin load argument and stopped at the command's existing single-directory-name check. The successful invocation used `fixture`. |

The workspace tests had 33 local extracted input files in `data/schema` and `data/world`.
Their paths and SHA-256 digests matched the baseline inputs. Data-dependent gameplay tests had
real schema and world inputs. Oracle dump cases and local game Mirror/auth wire-vector cases
required artifacts absent in this checkout and could return early. The Central Server live test
and the manual gameplay benchmark were explicitly ignored. The official client was outside
this validation run.

The tick runtime tests exercise real worker execution, stable packed-state bytes and order,
bounded queue rejection with owner fallback, and index-preserving results. SCP-1853 has
synthetic direct/batch parity with a trigger collider and the original visibility gates. The
clock tests cover 30/60/100/128/160/200/255 Hz with virtual time. Gameplay and replication cadence
are held on their legacy paths in the server, so those clock tests cover only the timing engine.
