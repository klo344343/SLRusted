"""Compare bounded server physics executors on Windows using a prebuilt runtime_session."""

import argparse
import csv
import os
from pathlib import Path
import re
import runpy
from statistics import median


def measure(run, binary, arguments, rust, rapier):
    env = dict(os.environ, SLRUSTED_BENCH_WORKERS=str(rust),
               SLRUSTED_BENCH_RAPIER_WORKERS=str(rapier))
    env.pop("SLRUSTED_PROFILE_OUT", None)
    sample = run(binary, arguments, env)
    output = sample.pop("output")
    if sample.pop("exit_code") != 0:
        raise RuntimeError(output[-1500:])
    for name, prefix in (("frame (total)", ""), ("net_send", "net_")):
        line = next(line for line in output.splitlines() if line.startswith(name + ":"))
        for percentile in ("p50", "p95", "p99", "max"):
            value = re.search(rf"\b{percentile} (\d+(?:\.\d+)?)", line)
            sample[f"{prefix}{percentile}_ns"] = round(float(value[1]) * 1000)
    sample["wire_bytes"] = int(re.search(r"batched bytes total: (\d+)", output)[1])
    steps = re.search(r"StepCounts \{ sequential: (\d+), parallel: (\d+) \}", output)
    sample["stable_steps"], sample["parallel_steps"] = map(int, steps.groups())
    work = re.search(r"(\d+) jobs executed.*?(\d+) motor clearance", output)
    sample["jobs"], sample["motor_clearance_batches"] = map(int, work.groups()) if work else (0, 0)
    sweep = re.search(r"(\d+) motor sweeps\), (\d+) accepted of (\d+) prepared motor sweeps", output)
    keys = ("motor_sweep_batches", "motor_sweeps_accepted", "motor_sweeps_prepared")
    sample.update(zip(keys, map(int, sweep.groups()) if sweep else (0, 0, 0)))
    return sample


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("benchmark", type=Path, help="release runtime_session executable with rapier-parallel")
    parser.add_argument("--repeat", type=int, default=3)
    parser.add_argument("--rapier-workers", nargs="+", type=int, default=[2, 4])
    parser.add_argument("--gameplay-workers", type=int, default=2)
    parser.add_argument("--diagnostic", action="store_true",
                        help="include samples with variable wire counts and mark them unpaired")
    parser.add_argument("--output", type=Path, required=True, help="new aggregate CSV file")
    args = parser.parse_args()
    if args.repeat < 3 or min(args.rapier_workers) < 2 or args.gameplay_workers < 2:
        parser.error("require three pairs and at least two workers in each tested pool")
    benchmark = args.benchmark.resolve(strict=True)
    run = runpy.run_path(str(Path(__file__).with_name("round15-paired-bench.py")))["run"]
    variants = [(0, 0), (args.gameplay_workers, 0)]
    variants.extend((0, n) for n in dict.fromkeys(args.rapier_workers))
    variants.append((args.gameplay_workers, min(args.rapier_workers)))
    with args.output.open("x", encoding="utf-8", newline="") as output:
        writer = None
        for players, pickups, cadence, crouch in (
            (20, 0, 60, True), (64, 0, 60, True), (100, 0, 100, True),
            (20, 500, 60, False), (64, 500, 100, True), (100, 500, 128, True),
        ):
            cli = ["--physics", "--players", str(players), "--pickups", str(pickups),
                   "--tickrate", str(cadence), "--ticks", str(5 * cadence)]
            if crouch:
                cli.append("--crouch")
            samples = {variant: [] for variant in variants}
            for trial in range(-1, args.repeat):
                order = variants if trial % 2 else reversed(variants)
                for rust, rapier in order:
                    row = measure(run, benchmark, cli, rust, rapier)
                    if trial >= 0:
                        samples[rust, rapier].append(row)
            signatures = {(m["wire_bytes"], m["stable_steps"] + m["parallel_steps"])
                          for rows in samples.values() for m in rows}
            if len(signatures) != 1 and not args.diagnostic:
                raise RuntimeError(f"unequal work for {players} players, {pickups} pickups: {signatures}")
            for (rust, rapier), rows in samples.items():
                combined = dict(players=players, pickups=pickups, tickrate=cadence, crouch=int(crouch),
                                runs=len(rows), gameplay_workers=rust, rapier_workers=rapier,
                                equal_work=int(len(signatures) == 1),
                                wire_bytes_min=min(row["wire_bytes"] for row in rows),
                                wire_bytes_max=max(row["wire_bytes"] for row in rows))
                combined.update((key, round(median(row[key] for row in rows))) for key in rows[0])
                if writer is None:
                    writer = csv.DictWriter(output, fieldnames=list(combined), lineterminator="\n")
                    writer.writeheader()
                writer.writerow(combined)
            output.flush()
            print(f"Measured {players} players and {pickups} pickups at {cadence} TPS", flush=True)


if __name__ == "__main__":
    main()
