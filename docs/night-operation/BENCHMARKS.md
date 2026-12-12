# Benchmarks — night operation

Acceptance builds and measurements use `D:/SLRusted-night/target-codex`. The baseline
executable was copied from the isolated build before rebuilding the integration source.
Timed measurements use prebuilt binaries, with the build mutex held and a process check
around each sample for concurrent compilers or test runners.

## Instruments identified in the baseline

- `crates/sl-worker-pool/benches/runtime.rs` — worker pool overhead.
- `crates/sl-scheduler` audit/simulation harnesses (10–1000 systems, virtual clocks).
- `tools/calibrate-runtime.py` — worker-stage budgets and tail checks; writes a TOML
  fragment, never changes live policy.
- `sl-net/examples/replication_audit.rs` — late-join replication, 800–2000 objects.
- `crates/slrusted` runtime session example and session benchmark (strict mode rejects
  cross-process byte-count comparisons with extracted physics).

## Required before publishing any number

1. Record exact commit, workload (players/objects/ticks/seed), build flags and worker count.
2. Verify both sides ran the same workload and that no other build/test overlapped.
3. Report p50/p95/p99 and variance; label short local runs as synthetic, not client results.
4. Never claim acceleration without a measured A/B on an equal workload.
