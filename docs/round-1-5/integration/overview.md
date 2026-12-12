# Round 1.5 integration

Status: **NOT READY FOR RESOURCE ARCHITECTURE** until the remaining benchmark gaps and regressions,
independent semantic limitations and client acceptance evidence are resolved. Six source branches were
merged with history on `integration/round-1-5`; `main` and source branches were not modified.

The continuation restricted SLForge game API access to direct console-command callbacks, added
request identities for retryable service operations, bounded profiling records and thread metadata,
validated Mirror MTU limits, and fixed another swept-panel broad-phase omission. The restrictions
are deliberate and described in `slforge-validation.md`. Current checks and omissions are recorded
in `test-results.md`, `benchmark-comparison.md` and `remaining-backlog.md`.
