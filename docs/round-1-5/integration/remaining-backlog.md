# Next-stage backlog

Round 1.5 results have been accepted with the limitations below. They remain open for the next
stage; readiness for Resource Architecture or multicore runtime is not established.

1. Independently review the restricted SLForge command-scope ownership contract and its unsafe
   invariants. Restoring Game API access from event handlers requires a safe redesign. Verify
   abandoned retry handling and ABI evolution before exposing the experimental API more broadly.
2. Measure profiling overhead under sustained production-like workloads. Session transitions
   now reject a new session until previous records are drained and open spans finish; a leaked
   span can consequently prevent a new collection for the rest of the process. Once spans
   finish, callers must drain the previous results before retrying. Active collection serializes
   span registration and finalization with session transitions, so contention and its effect on
   latency still require measurement. A snapshot with open spans is deliberately marked
   incomplete, and its dropped count includes those unfinished spans.
3. Extend client-visible and independent physics verification; the differential oracle shares
   primitive intersection mathematics. The owner must run client acceptance; bot reconnect used
   different connection IDs, and the exact number of conditional test skips is unavailable.
4. Investigate the measured full-dirty owned-replication p50 regression and variable packed p99.
   Session with physics did not have stable matching byte counts. Measure production plugin
   callbacks, ownership churn, authenticated UDP and missing process-wide allocation metrics.
5. Design and independently review the resource boundaries and ordering needed for multicore
   execution. No new scheduler,
   resource architecture, work stealing or native patching is implemented by this checkpoint.
