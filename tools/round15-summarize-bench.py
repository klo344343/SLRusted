"""Summarize raw paired-benchmark JSONL without implying full state equivalence."""

import argparse
import csv
import json
import re
import statistics
from collections import defaultdict
from pathlib import Path


def latency(record):
    output = record["output"]
    found = re.search(r"p50_ns=(\d+) p95_ns=(\d+) p99_ns=(\d+) max_ns=(\d+)", output)
    if found:
        return dict(zip(("p50_ns", "p95_ns", "p99_ns", "max_ns"), map(int, found.groups())))
    found = re.search(r"frame \(total\): mean [\d.]+ p50 ([\d.]+) p95 ([\d.]+) p99 ([\d.]+) max ([\d.]+) us", output)
    if found:
        return dict(zip(("p50_ns", "p95_ns", "p99_ns", "max_ns"), (float(x) * 1000 for x in found.groups())))
    found = re.search(r"per_tick=([\d.]+) ns", output)
    return {"mean_ns": float(found.group(1))} if found else {}


def detailed_metrics(record):
    values = {}
    body = ""
    for line in record["output"].splitlines():
        match = re.match(r"bodies (\d+) (\w+):", line)
        if match:
            body = f"bodies_{match.group(1)}_{match.group(2)}_"
        match = re.match(r"(.+): mean ([\d.]+) us, p95 ([\d.]+) us, p99 ([\d.]+) us", line)
        if match:
            name = re.sub(r"[^a-z0-9]+", "_", match.group(1).lower()).strip("_")
            prefix = body if name in ("physics", "mirror_snapshot_rpc_and_batching_one_observer") else ""
            for suffix, value in zip(("mean_ns", "p95_ns", "p99_ns"), match.groups()[1:]):
                values[f"{prefix}{name}_{suffix}"] = float(value) * 1000
        match = re.match(r"(.+): ([\d.]+) ns/call;.*managed thread allocated bytes: (\d+|not measured)", line)
        if match:
            name = re.sub(r"[^a-z0-9]+", "_", match.group(1).lower()).strip("_")
            values[f"ffi_{name}_ns_per_call"] = float(match.group(2))
            if match.group(3) != "not measured":
                values[f"ffi_{name}_managed_allocated_bytes"] = int(match.group(3))
    return values


def evidence(record):
    text = record["output"]
    patterns = (
        r"messages=\d+ bytes=\d+ checksum=[0-9a-f]+(?: batches=\d+ wire_bytes=\d+)?",
        r"batched bytes total: \d+",
        r"final: \d+ net objects, \d+ pickups tracked",
        r"syncvar_fingerprint=[0-9a-f]+",
        r"(?:chamber )?state hash [0-9a-f]+",
    )
    return tuple(match for pattern in patterns for match in re.findall(pattern, text))


def counters(record):
    text = record["output"]
    values = {}
    for name in ("allocations", "allocated_bytes", "messages", "bytes", "batches", "wire_bytes"):
        found = re.search(rf"(?:^|\s){name}=(\d+)", text)
        if found:
            values[name] = int(found.group(1))
    found = re.search(r"batched bytes total: (\d+)", text)
    if found:
        values["batched_bytes"] = int(found.group(1))
    return values


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("raw", type=Path)
    parser.add_argument("csv", type=Path)
    parser.add_argument("summary", type=Path)
    args = parser.parse_args()
    runs = [json.loads(line) for line in args.raw.read_text(encoding="utf-8").splitlines()]
    groups = defaultdict(lambda: defaultdict(list))
    for record in runs:
        if record["pair"] >= 0:
            groups[record["case"]][record["side"]].append(record)
    rows = []
    lines = ["# Benchmark comparison", "", "Median of the five per-run metrics; see raw JSONL for every pair. "
             "Evidence matches are workload smoke checks, not proof of full equivalence.", "",
             "| Scenario | Metric | Baseline / off | Candidate / on | Unit | Evidence |", "| --- | --- | ---: | ---: | --- | --- |"]
    for case, sides in sorted(groups.items()):
        if set(sides) != {"A", "B"} or len(sides["A"]) != len(sides["B"]):
            continue
        ea = {evidence(r) for r in sides["A"]}
        eb = {evidence(r) for r in sides["B"]}
        status = "not available" if ea == {()} and eb == {()} else ("match" if ea == eb and len(ea) == 1 else "DIFFER")
        standard_metrics = ("p50_ns", "p95_ns", "p99_ns", "max_ns", "mean_ns", "wall_ns", "cpu_ns", "peak_rss_bytes",
                            "allocations", "allocated_bytes", "messages", "bytes", "batches", "wire_bytes", "batched_bytes")
        extra_metrics = sorted({key for records in sides.values() for record in records for key in detailed_metrics(record)})
        for metric in (*standard_metrics, *extra_metrics):
            values = {}
            for side in ("A", "B"):
                entries = []
                for record in sides[side]:
                    value = latency(record).get(metric, counters(record).get(metric, detailed_metrics(record).get(metric, record.get(metric))))
                    if value is not None:
                        entries.append(value)
                if len(entries) == len(sides[side]):
                    values[side] = statistics.median(entries)
            if set(values) != {"A", "B"}:
                continue
            unit = ("bytes" if metric.endswith("_bytes") or metric in ("bytes", "batched_bytes")
                    else "count" if metric in ("allocations", "messages", "batches") else "ns")
            precision = 2 if metric.endswith("_ns_per_call") else 0
            row = [case, metric, f"{values['A']:.{precision}f}", f"{values['B']:.{precision}f}", unit, len(sides["A"]), status]
            rows.append(row)
            lines.append(f"| {case} | {metric} | {row[2]} | {row[3]} | {unit} | {status} |")
    with args.csv.open("w", encoding="utf-8", newline="") as output:
        writer = csv.writer(output)
        writer.writerow(("scenario", "metric", "baseline", "candidate", "unit", "pairs", "evidence"))
        writer.writerows(rows)
    args.summary.write_text("\n".join(lines) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
