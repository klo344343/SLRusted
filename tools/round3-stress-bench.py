"""Reproduce the offline Round 3 session matrix with a prebuilt Windows runtime_session."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
from statistics import median

SEQUENTIAL = (0, 0)
WORKERS_ONLY = (2, 0)
RAPIER_ONLY = (0, 2)
COMBINED = (2, 2)
RATES = (60, 120, 128, 200, 255)
SEED = 12345


def matrix():
    for rate in RATES:
        yield f"cadence-{rate}", rate, 2, 1, []
    for count in (50, 100, 200, 500):
        yield f"dummy-{count}", 255, 2, 1, ["--dummies", str(count)]
    for count in (100, 500, 1000, 1600):
        yield f"pickup-{count}", 120, 2, 1, [
            "--pickups", str(count), "--settle-ticks", "720", "--recovery-ticks", "240",
        ]
        yield f"scp018-{count}", 120, 2, 1, ["--scp018", str(count)]
    yield "dense-he", 120, 4, 1, ["--he", "500", "--dense", "--recovery-ticks", "240"]
    yield "combined", 255, 2, 1, ["--dummies", "200", "--pickups", "500", "--scp018", "500"]
    yield "extreme-spread", 120, 4, 1, [
        "--dummies", "200", "--scp018", "1600", "--he", "1600",
        "--recovery-ticks", "240",
    ]
    yield "fuse-recovery", 60, 90, 1, [
        "--dummies", "50", "--scp018", "100", "--recovery-ticks", "180",
    ]


def digest(path):
    checksum = hashlib.sha256()
    with path.open("rb") as source:
        for chunk in iter(lambda: source.read(1024 * 1024), b""):
            checksum.update(chunk)
    return checksum.hexdigest()


def fields(line):
    return {key: float(value) if "." in value else int(value)
            for key, value in (field.split("=", 1) for field in line.split()[2:])}


def summarize(raw):
    output = raw["output"]
    phases = {line.split()[1]: fields(line) for line in output.splitlines()
              if line.startswith("PHASE ")}
    populations = {line.split()[1]: fields(line) for line in output.splitlines()
                   if line.startswith("POP ")}
    timings = {}
    for line in output.splitlines():
        name, _, remainder = line.partition(":")
        if name.endswith(("frame_with_send", "game_tick", "net_send")):
            timings[name] = {key: float(value) for key, value in
                             re.findall(r"\b(p50|p95|p99|max) ([0-9.]+)", remainder)}
    jobs = re.search(r"(\d+) jobs executed", output)
    return {"phases": phases, "populations": populations, "histogram_us": timings,
            "worker_jobs": int(jobs[1]) if jobs else 0}


def signature(summary):
    pop = summary["populations"]
    phases = summary["phases"]
    return (phases["load"]["ticks"], phases["load"]["mirror_bytes"],
            *(tuple(v[key] for key in
                    ("dummies", "pickups", "scp018", "scp018_activated", "he",
                     "bodies", "awake", "contact_pairs", "active_pairs", "steps"))
              for name, v in sorted(pop.items())))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--repeat", type=int, default=3)
    parser.add_argument("--cases", nargs="+", help="choose named matrix rows")
    parser.add_argument("--mode", choices=("both", "sequential", "workers", "rapier", "adaptive", "all"), default="both")
    parser.add_argument("--profile", action="store_true", help="collect one separate profile per mode")
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if args.repeat < 1:
        parser.error("--repeat must be positive")
    cases = list(matrix())
    if args.cases:
        unknown = set(args.cases) - {case[0] for case in cases}
        if unknown:
            parser.error(f"unknown cases: {', '.join(sorted(unknown))}")
        cases = [case for case in cases if case[0] in args.cases]
    modes = {
        "sequential": (SEQUENTIAL,), "workers": (WORKERS_ONLY,),
        "rapier": (RAPIER_ONLY,), "adaptive": (COMBINED,),
        "both": (SEQUENTIAL, COMBINED),
        "all": (SEQUENTIAL, WORKERS_ONLY, RAPIER_ONLY, COMBINED),
    }[args.mode]
    args.out.mkdir(parents=True, exist_ok=False)
    run = runpy.run_path(str(Path(__file__).with_name("round15-paired-bench.py")))["run"]
    metadata = {"binary": str(binary), "sha256": digest(binary), "seed": SEED,
                "repeat": args.repeat, "cases": cases, "modes": modes}
    (args.out / "manifest.json").write_text(json.dumps(metadata, indent=2), encoding="utf-8")
    with (args.out / "samples.jsonl").open("x", encoding="utf-8") as raw_out, (
        args.out / "summary.jsonl"
    ).open("x", encoding="utf-8") as summary_out:
        for case, rate, seconds, observers, options in cases:
            cli = ["--scenario", "stress", "--physics", "--players", str(observers),
                   "--tickrate", str(rate), "--ticks", str(rate * seconds), *options]
            samples = {mode: [] for mode in modes}
            trials = list(range(-1, args.repeat))
            if args.profile:
                trials.append(args.repeat)
            for trial in trials:
                order = modes if trial % 2 else tuple(reversed(modes))
                for workers, rapier in order:
                    env = dict(os.environ, SLRUSTED_BENCH_WORKERS=str(workers),
                               SLRUSTED_BENCH_RAPIER_WORKERS=str(rapier),
                               SLRUSTED_BENCH_MOTOR_MIN_PLAYERS="0")
                    env.pop("SLRUSTED_PROFILE_OUT", None)
                    profiled = trial == args.repeat
                    if profiled:
                        env["SLRUSTED_PROFILE_OUT"] = str(
                            (args.out / f"{case}-{workers}-{rapier}-profile").resolve()
                        )
                    raw = run(binary, cli, env)
                    row = {"case": case, "trial": trial, "workers": workers, "rapier": rapier,
                           "profiled": profiled, **raw}
                    raw_out.write(json.dumps(row) + "\n")
                    raw_out.flush()
                    if raw["exit_code"]:
                        raise RuntimeError(f"{case} failed:\n{raw['output'][-2500:]}")
                    if 0 <= trial < args.repeat:
                        samples[workers, rapier].append((summarize(raw), raw))
            signatures = {signature(sample) for rows in samples.values() for sample, _ in rows}
            for (workers, rapier), rows in samples.items():
                load = [data["histogram_us"]["load frame_with_send"] for data, _ in rows]
                row = {"case": case, "workers": workers, "rapier": rapier, "runs": args.repeat,
                       "equal_counts_and_bytes": len(signatures) == 1,
                       "histogram_upper_us": {key: median(run[key] for run in load) for key in load[0]},
                       "phase_wall_seconds": median(data["phases"]["load"]["wall_seconds"] for data, _ in rows),
                       "peak_rss_bytes": median(raw["peak_rss_bytes"] for _, raw in rows),
                       "process_cpu_ns": median(raw["cpu_ns"] for _, raw in rows),
                       "runs_detail": [data for data, _ in rows]}
                summary_out.write(json.dumps(row) + "\n")
                summary_out.flush()
            print(f"{case}: complete, equal counts and bytes = {len(signatures) == 1}", flush=True)


if __name__ == "__main__":
    main()
