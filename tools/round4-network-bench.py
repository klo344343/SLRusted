#!/usr/bin/env python3
"""Alternating A/B runner for the Round 4 network replication stage.

Runs two prebuilt `round4_emit_bench` binaries in alternating order over the same scenarios and
reports the median of each run's p50/p95/p99, so a single noisy run cannot decide a comparison.
The machine is shared: the processor load is sampled around every run and printed, but the tool
cannot attribute CPU time to a competing process.

Usage (PowerShell, Windows):
    python -I tools/round4-network-bench.py \
        --a D:/SLRusted-night/round4-target-network-baseline/release/examples/round4_emit_bench.exe \
        --b D:/SLRusted-night/round4-target-network/release/examples/round4_emit_bench.exe \
        --out D:/SLRusted-night/temp/round4-network --reps 5

Every scenario is `objects:observers:dirty`. The label of `--a` is `baseline`, `--b` is
`candidate`. A scenario is skipped (and marked) when a run fails or prints no data.
"""

import argparse
import json
import os
import platform
import re
import statistics
import subprocess
import sys
import time

STAGE = re.compile(
    r"^(prepare|emit1|production): p50_ns=(\d+) p95_ns=(\d+) p99_ns=(\d+) max_ns=(\d+) "
    r"sum_ns=(\d+) messages=(\d+) bytes=(\d+)"
)
HEADER = re.compile(r"objects=(\d+) observers=(\d+) dirty=(\d+)%")


def cpu_load_percent():
    """Best-effort current processor load (integer percent), or None when unavailable."""
    if platform.system() == "Windows":
        try:
            out = subprocess.run(
                [
                    "powershell",
                    "-NoProfile",
                    "-Command",
                    "(Get-CimInstance Win32_Processor).LoadPercentage",
                ],
                capture_output=True,
                text=True,
                timeout=20,
                check=False,
            ).stdout.strip()
            values = [int(v) for v in out.splitlines() if v.strip().isdigit()]
            return max(values) if values else None
        except (OSError, subprocess.SubprocessError, ValueError):
            return None
    try:
        load1, _, _ = os.getloadavg()
        return round(load1 / (os.cpu_count() or 1) * 100)
    except OSError:
        return None


def run(binary, objects, observers, dirty, ticks, mode, timeout):
    command = [binary, str(objects), str(observers), str(dirty), str(ticks), mode]
    started = time.monotonic()
    result = subprocess.run(
        command, capture_output=True, text=True, timeout=timeout, check=False
    )
    elapsed = time.monotonic() - started
    stages = {}
    header = None
    for line in result.stdout.splitlines():
        match = STAGE.match(line)
        if match:
            stages[match.group(1)] = {
                "p50_ns": int(match.group(2)),
                "p95_ns": int(match.group(3)),
                "p99_ns": int(match.group(4)),
                "max_ns": int(match.group(5)),
                "sum_ns": int(match.group(6)),
                "messages": int(match.group(7)),
                "bytes": int(match.group(8)),
            }
        else:
            match = HEADER.search(line)
            if match:
                header = {
                    "objects": int(match.group(1)),
                    "observers": int(match.group(2)),
                    "dirty": int(match.group(3)),
                }
    return {
        "ok": result.returncode == 0 and len(stages) == 3,
        "returncode": result.returncode,
        "elapsed_s": round(elapsed, 3),
        "stages": stages,
        "header": header,
        "stderr": result.stderr.strip()[-400:],
    }


def median_of(samples, stage, field):
    values = [sample["stages"][stage][field] for sample in samples]
    return int(statistics.median(values))


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--a", required=True, help="baseline binary")
    parser.add_argument("--b", required=True, help="candidate binary")
    parser.add_argument(
        "--scenarios",
        default="950:20:10,950:50:10,950:64:10,950:100:10,950:50:50,950:100:50,950:200:10",
        help="comma separated objects:observers:dirty",
    )
    parser.add_argument("--ticks", type=int, default=60)
    parser.add_argument(
        "--mode",
        default="rotate",
        choices=("rotate", "stable", "churn"),
        help="dirty pattern: rotating window, constant set, or constant set plus spawn/destroy",
    )
    parser.add_argument("--reps", type=int, default=5)
    parser.add_argument("--timeout", type=int, default=600)
    parser.add_argument("--out", default=".")
    parser.add_argument(
        "--sample-load",
        action="store_true",
        help="sample processor load once per repetition (slow: starts PowerShell)",
    )
    parser.add_argument("--label-a", default="baseline")
    parser.add_argument("--label-b", default="candidate")
    args = parser.parse_args()

    os.makedirs(args.out, exist_ok=True)
    stamp = time.strftime("%Y%m%d-%H%M%S")
    raw_path = os.path.join(args.out, f"network-ab-{stamp}.jsonl")

    report = []
    with open(raw_path, "w", encoding="utf-8") as raw:
        raw.write(
            json.dumps(
                {
                    "event": "start",
                    "time": stamp,
                    "a": args.a,
                    "b": args.b,
                    "reps": args.reps,
                    "ticks": args.ticks,
                    "mode": args.mode,
                    "load": cpu_load_percent(),
                }
            )
            + "\n"
        )
        for scenario in args.scenarios.split(","):
            objects, observers, dirty = (int(part) for part in scenario.split(":"))
            pairs = []
            skipped = False
            for rep in range(args.reps):
                # Alternate the order so a drifting machine load does not favour one binary.
                order = [(args.label_a, args.a), (args.label_b, args.b)]
                if rep % 2 == 1:
                    order.reverse()
                pair = {}
                load = cpu_load_percent() if args.sample_load else None
                for label, binary in order:
                    load_before = load
                    sample = run(
                        binary,
                        objects,
                        observers,
                        dirty,
                        args.ticks,
                        args.mode,
                        args.timeout,
                    )
                    sample["label"] = label
                    sample["load_before"] = load_before
                    raw.write(json.dumps({"event": "run", "scenario": scenario, **sample}) + "\n")
                    if not sample["ok"]:
                        skipped = True
                        print(
                            f"skip {scenario}: {label} exited {sample['returncode']} "
                            f"({sample['stderr']})",
                            file=sys.stderr,
                        )
                        break
                    pair[label] = sample
                if skipped:
                    break
                if len(pair) == 2:
                    pairs.append(pair)

            if skipped or not pairs:
                report.append(
                    {
                        "objects": objects,
                        "observers": observers,
                        "dirty": dirty,
                        "skipped": True,
                    }
                )
                continue

            entry = {
                "objects": objects,
                "observers": observers,
                "dirty": dirty,
                "mode": args.mode,
                "pairs": len(pairs),
                "stages": {},
            }
            for stage in ("prepare", "emit1", "production"):
                entry["stages"][stage] = {}
                for label in (args.label_a, args.label_b):
                    samples = [pair[label] for pair in pairs]
                    entry["stages"][stage][label] = {
                        "p50_ns": median_of(samples, stage, "p50_ns"),
                        "p95_ns": median_of(samples, stage, "p95_ns"),
                        "p99_ns": median_of(samples, stage, "p99_ns"),
                        "min_p50_ns": min(
                            sample["stages"][stage]["p50_ns"] for sample in samples
                        ),
                        "min_p95_ns": min(
                            sample["stages"][stage]["p95_ns"] for sample in samples
                        ),
                    }
                base = entry["stages"][stage][args.label_a]
                cand = entry["stages"][stage][args.label_b]
                entry["stages"][stage]["delta_p95_pct"] = round(
                    (cand["p95_ns"] - base["p95_ns"]) / base["p95_ns"] * 100, 2
                )
                entry["stages"][stage]["delta_min_p50_pct"] = round(
                    (cand["min_p50_ns"] - base["min_p50_ns"])
                    / base["min_p50_ns"]
                    * 100,
                    2,
                )
            report.append(entry)
            raw.write(json.dumps({"event": "pair", **entry}) + "\n")

            stages = entry["stages"]
            print(
                f"mode={args.mode} objects={objects} observers={observers} dirty={dirty}% pairs={entry['pairs']} "
                f"prepare p95 {stages['prepare'][args.label_a]['p95_ns']/1000:.1f}"
                f"->{stages['prepare'][args.label_b]['p95_ns']/1000:.1f}us "
                f"({stages['prepare']['delta_p95_pct']:+.1f}%) "
                f"production p95 {stages['production'][args.label_a]['p95_ns']/1000:.1f}"
                f"->{stages['production'][args.label_b]['p95_ns']/1000:.1f}us "
                f"({stages['production']['delta_p95_pct']:+.1f}%) "
                f"min_p50 {stages['production'][args.label_a]['min_p50_ns']/1000:.1f}"
                f"->{stages['production'][args.label_b]['min_p50_ns']/1000:.1f}us "
                f"({stages['production']['delta_min_p50_pct']:+.1f}%)"
            )

    summary_path = os.path.join(args.out, f"network-ab-{stamp}-summary.json")
    with open(summary_path, "w", encoding="utf-8") as summary:
        json.dump({"raw": raw_path, "report": report}, summary, indent=2)
    print(f"raw: {raw_path}")
    print(f"summary: {summary_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
