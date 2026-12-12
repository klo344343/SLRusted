# Physics validation

The branch differential oracle compares broad-phase and early-exit paths against a reference that
shares primitive intersection mathematics. It is not an independent PhysX oracle. Its fixed,
randomized and dynamic tests cover raycasts, sphere casts, overlaps, layer filters, equal-distance
ordering and invalidation; they cannot establish complete client equivalence.

An additional regression found the sampled sweep could omit a rotating panel with a translated
center. The margin now bounds the animated center and applies motions in reverse matrix-application
order, with normalized rotation angles. The offset-center test failed before the fix and the
44-test physics library suite passed afterward. Floating-point rounding and inputs outside tested
ranges remain limitations; the extra margin can increase broad-phase candidates. In the common
query workload median mean time was 87.92 → 79.26 µs with no extra sweeps and 397.54 → 367.95 µs
with 100 legacy sweeps; these measurements do not isolate sweep-margin cost. Some Rapier dynamics
cases regressed (100 moving bodies: 599.12 → 630.11 µs mean), while others varied less. See
`benchmark-comparison.md` for all pairs and limits. A state fingerprint is a smoke signal, not
evidence of complete equivalence.
