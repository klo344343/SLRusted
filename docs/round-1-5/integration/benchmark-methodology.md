# Benchmark methodology

Baseline is commit `4c86cfe49e404c36749c2d40037a5a2f30a1f383`, exported to a separate local
snapshot and compiled into a separate target directory. Candidate is this integration. The
`schema` and `world` files in both snapshots were compared by SHA-256: 33 files, no differences.
No keys or extracted files are recorded here. Session source is identical between versions;
common replication and idle workloads are compiled against both versions. Physics uses the
baseline's common benchmark source on both sides, so its fingerprint is a limited smoke signal.

`tools/round15-paired-bench.py` performs one warmup per binary followed by at least five pairs,
alternating order, records each binary hash, arguments, exit status, wall time, process CPU and
peak working set where available, plus complete program output. Runs must be made only after all
heavy builds and tests finish. Windows process CPU granularity and sampling can limit precision.
Session frame histograms and replication byte counters describe simulated work, not real clients
or full packet delivery. The UDP workload uses real loopback datagrams and validates every
protocol-rejection response; it does not represent authenticated gameplay. Matching
counters/fingerprints are necessary checks, not proof of equal intermediate state. Allocation
counts are available only in the instrumented idle/active workload; production plugin callbacks,
ownership churn and other unsupported metrics must not be fabricated.
