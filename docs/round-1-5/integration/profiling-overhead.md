# Profiling overhead and limits

Five isolated pairs on the 20-player Session workload compared feature-off with feature-on
without collection and with active collection. Per-run histogram p95 medians were 181 versus
181 µs for inactive and 128 versus 181 µs for active collection; p99 medians were 181 versus
181 µs and 181 versus 223.7 µs respectively. The paired feature-off runs differ across the two
experiments, and the histogram buckets are coarse, so these numbers are indicative rather than
precise percentages. All five active reports marked `complete=true` and recorded zero dropped
samples. See `benchmark-comparison.md` and its raw JSONL for individual runs and other metrics.

Starting an inactive span takes no lifecycle lock; registration and finalization of an active
span do take that lock, including finalization after shutdown. A new collection is refused while
previous results are undrained or spans remain open. A snapshot with unfinished spans is marked
incomplete; a span that outlives shutdown is counted as lost when it eventually closes. If a span
is leaked permanently, later collection remains blocked rather than mixing samples across
sessions. Longer production-like and contention measurements remain necessary.
