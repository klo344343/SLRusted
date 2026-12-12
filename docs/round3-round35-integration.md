# Round 3 + 3.5 integration checkpoint

Baseline: `c783651`; all 15 requested Rapier, projectile, inventory and network commits were cherry-picked in the requested order without textual conflicts. Formatting, combined README/PLAN and the Round 4 handoff were committed separately. Sequential execution and separate pickup colliders remain the defaults; `SLRUSTED_COMPOUND_PICKUPS=1` is experimental.

Rapier initially failed two elevator grenade tests in persistent island consistency checks. A zero-duration Rapier step now synchronizes pending removals before contact arenas are released. Both tests and the repeated-wave cleanup tests pass. Cleanup cost on dense waves needs a separate isolated measurement. A door test selected an arbitrary extracted template and assumed it started closed; its setup now explicitly tests both transitions. No gameplay or protocol changes were made for that test.

On Windows with private `data/schema` and `data/world`, isolated `CARGO_TARGET_DIR`, two build jobs and incremental disabled:

- `cargo fmt --all -- --check`: passed.
- `cargo clippy --locked --workspace --all-targets -- -D warnings`: passed.
- `cargo test --locked --workspace --no-fail-fast`: passed; 1,877 passed, 0 failed, 3 ignored across harness summaries. Conditional early returns are not counted as ignored.
- `cargo build --locked --release -p slrusted -p sl-bot`: passed. A worktree-local ignored `target` junction points to the isolated target for the sl-bot test's fixed binary path.
- UDP `udp_connection_count_stress -- --ignored --nocapture`: passed; loopback smoke, not a load or client acceptance test.
- `replication_differential`: six passed.
- Teleport grounding, elevator/grenade, doors, lockers, DummyKeyEmulator, SCP-018 filter and gameplay, firearms and Rapier cleanup tests passed in the full run. `guard_shoots_class_d` passed here but remains a known random-sensitive flaky test.

Prior full attempts exposed the Rapier regression, the missing release path for sl-bot, and the nondeterministic door test; these were not hidden. Logs are local under `D:/SLRusted-night/14-*.log`. Real-client acceptance, serial-state cleanup on final pickup destruction, network backpressure and isolated performance acceptance remain open. No Round 4 optimization is included in this checkpoint.
