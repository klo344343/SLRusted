# Raw measurement artifacts

The completed paired results and per-run program output are retained locally at
`D:\SLRusted-round15-measurements-final\paired-runs.jsonl`; the execution log and active profiling
reports are alongside it. The JSONL records binary paths, SHA-256, arguments, result status,
wall time, sampled process CPU/peak working set and raw output. It is deliberately not committed:
never commit extracted game data, oracle dumps, key material or copied production logs. Aggregate
metrics and their limitations are in the adjacent benchmark comparison documents.
