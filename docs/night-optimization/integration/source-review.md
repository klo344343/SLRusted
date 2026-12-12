# Night optimization integration: source review

This is an integration review, not proof of production readiness. The original
branch reports are preserved in `docs/night-optimization/`; their performance and
safety claims must be read together with the corrections below.

## Findings

- The original Windows profiling clock interpreted 100 ns FILETIME ticks as
  nanoseconds. Integration corrects this and tests conversion and saturation.
  Completed-thread records were also lost; the collector now retains them until
  drained. Guards are bound to their originating thread. The remaining issues
  from this finding were corrected by Round 1.5 agent 04: collection is bounded
  and opt-in, allocator availability is distinct from installation, the harness
  no longer names process wall-minus-CPU as wait, and out-of-order guards no
  longer corrupt nesting. See the [agent 04 report](../../round-1-5/04-profiling.md)
  for the exact semantics, regressions and measured overhead. The Windows
  FILETIME fix and completed-thread retention were preserved.
- The replication benchmark does not add players before calling `on_ready`; it
  therefore does not exercise actual observer fan-out. This applies to both the
  baseline and the night branch. Its published ratios are not evidence of server
  acceleration. TickPlan previously retained disconnected connection vector
  capacity until scene clear; integration removes that entry on disconnect, with
  a regression that failed before the fix. Observer changes after plan preparation
  and lifecycle cases still need further byte-level tests.
- Physics `sphere_contacts` failed to stop before dynamic traversal after a
  static callback returned false. Integration adds a regression that failed before
  the fix. Conservative broad-phase behavior still needs differential tests for
  numerical boundaries, transformations, and equal-distance ordering.
- `PhysicsMode::Parallel { workers: 0 }` bypassed the checked constructor;
  integration validates this at pool creation and tests both feature modes.
  The physics benchmark's chamber hash covers the pickup, not the chamber itself.
- Dirty tracking caches can miss direct external SyncVar mutations. The merge
  history and report are retained, but the three gameplay files were restored to
  their pre-merge versions until invalidation is implemented and tested.
- The SLForge safety branch has interacting unresolved issues: a mutable server
  reference may overlap an active event-bus dispatch, a second start may replace
  a live ABI context, raw-pointer service calls expose an unsound safe interface,
  empty input is rejected, output bounds are bypassed on a managed path, and
  contexts retain a larger object graph than the original report suggests. An
  object handle can remain valid after destroy/recreate of the same ID without
  an intervening observation. The source changes were deferred; this does not
  establish that the pre-existing SLForge implementation is safe. Reentrancy,
  context ownership and lifecycle require further work before a safety claim.
- Config polling now counts the initial snapshot as the first gated poll, avoiding
  a second immediate stat. A same-size edit between a gated mtime check and reload
  can extend the existing race window. Movement trace's expensive lookup remains
  conditional.
- `ConnectionReset` now consumes a receive-budget slot; a loopback regression
  verifies the cap, subsequent service, and reply flush. Deterministic injected
  reset and WouldBlock coverage remains outstanding. The cap does not guarantee a
  tick deadline or prevent kernel-buffer drops.

No real client was launched. The server's standard timing and network protocol
were not intentionally changed by this integration.
