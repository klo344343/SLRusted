# Round 1.5 integration review — in progress

This is a checkpoint, not an acceptance report. The six source branches have been merged,
but their production behavior and the required validation and benchmarks remain under review.
Do not treat the merged branch as a verified server foundation.

## Findings and current treatment

- Event dispatch previously exposed game pointers while the event bus held a mutable server
  borrow. The game API is now available only within a direct console-command scope; player,
  connection, damage and nested callbacks cannot use it. Owner-thread and reentry guards run
  before native context references are created. This intentionally restricts plugin functionality
  and is not a complete reentrant game API.
- Service and drain calls now carry a monotonically increasing request ID. One pending response
  survives retries; mismatched or completed IDs cannot execute or evict it. The host checks ABI
  version 2 before installing function pointers. Host and SDK must be rebuilt together.
- Event-bus callbacks hold weak host references and expire on owner destruction. Finished profiling
  threads are registered only when they retain a record; outstanding records across sessions and
  nested span depth and scope-name lengths have hard limits. Start/stop transitions are serialized.
  Thread churn, nested-span and concurrent-guard regressions pass. An independently reproduced
  cross-session attribution failure is fixed by refusing a new session until the previous session
  is drained and its open spans finish; snapshots with open spans are incomplete. Active profiling
  now serializes span registration/finalization with session transitions; its overhead needs
  isolated measurement. A leaked open span can block later collections until process restart.
- Door and Tesla idle polling copied SyncVar bytes on every pass; the comparisons now borrow
  unchanged bytes and clone only when a cached value changes. Existing state-transition and
  external-mutation tests pass. The allocation-counting workload needs isolated measurement.
- Before the local config change, automatic polling compared only modification time and length,
  so an equal-size rewrite with the same timestamp could not trigger reload. The integration
  branch compares observed contents as well; this adds file reads at the polling interval and
  needs an isolated performance measurement. A focused regression passed locally.
- MTU 11 caused an intermediate unsigned subtraction overflow in `max_message_size`, even
  though the final result is positive. Zero and extreme MTUs also exposed arithmetic overflow.
  The checked constructor now accepts thresholds from 15 through LiteNetLib's fixed 1024-byte MTU;
  direct size calculations saturate for invalid values, and invalid channels are rejected. Tests
  cover the boundaries and the packed/legacy oversized-message differential path. `new` remains
  an infallible convenience constructor and panics for invalid programmatic configuration;
  callers handling external configuration must use `try_new`.

The agent reports in the parent directory are historical reports for separate branches; their
test, smoke and benchmark results do not establish the state of this integration.
