"""Calibrate entity-state packing on a quiet host with a prebuilt release benchmark."""

import argparse
from pathlib import Path
import re
from statistics import median
from subprocess import run


SIZES = (128, 512, 1024, 2048)
CACHE_BYTES = 4 * 1024 * 1024
KEY_VALUE = re.compile(r"\b(\w+)=([0-9a-f]+)\b")
RUNTIME = re.compile(r"quota (\d+).*?(\d+) parallel batches.*?last packing payload (\d+) bytes")


def sample(binary, objects, workers):
    args = [str(binary), str(workers), str(objects), "1", "0", str(CACHE_BYTES)]
    output = run(args, check=True, capture_output=True, text=True).stdout
    packed = next(line for line in output.splitlines() if line.startswith("path=packed "))
    fields = dict(KEY_VALUE.findall(packed))
    signature = tuple(fields[key] for key in ("messages", "bytes", "wire_bytes", "checksum"))
    runtime = RUNTIME.search(output)
    quota, batches, payload_bytes = (map(int, runtime.groups()) if runtime else (0, 0, 0))
    return signature, int(fields["p95_ns"]), int(fields["p99_ns"]), quota, batches, payload_bytes


def select(results, candidates):
    choices = []
    for workers in candidates:
        band = []
        for objects in (*SIZES, None):
            if objects is not None:
                base = results[objects, 0]
                rows = results[objects, workers]
                p95 = median(row[1] for row in rows) / median(row[1] for row in base)
                p99 = median(row[2] for row in rows) / median(row[2] for row in base)
                eligible = all(row[3] == workers and row[4] > 0 for row in rows)
                if eligible and p95 <= 0.9 and p99 <= 1.05:
                    band.append((int(median(row[5] for row in rows)), p95))
                    continue
            if band:
                choices.append((workers, band))
                band = []
    if not choices:
        return None
    workers, band = min(choices, key=lambda item: (-len(item[1]), median(x[1] for x in item[1]), item[0]))
    return workers, band[0][0], band[-1][0]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("benchmark", type=Path, help="release runtime_packing executable")
    parser.add_argument("--physical-cores", type=int, required=True,
                        help="physical cores available to the server after host limits")
    parser.add_argument("--workers", nargs="+", type=int, default=[2, 4, 6])
    parser.add_argument("--repeat", type=int, default=3)
    parser.add_argument("--output", type=Path, required=True, help="new TOML fragment")
    args = parser.parse_args()
    if not 2 <= args.physical_cores <= 64 or args.repeat < 3:
        parser.error("require 2..64 physical cores and at least 3 measured pairs")
    binary = args.benchmark.resolve(strict=True)
    workers = sorted({n for n in args.workers if 2 <= n <= args.physical_cores})
    if not workers or args.output.exists():
        parser.error("require at least one eligible worker count and a new output file")
    results = {}
    for objects in SIZES:
        for n in [0, *workers]:
            sample(binary, objects, n)
            results[objects, n] = []
        for repeat in range(args.repeat):
            order = [0, *workers]
            if repeat % 2:
                order.reverse()
            for n in order:
                results[objects, n].append(sample(binary, objects, n))
        signatures = {row[0] for n in [0, *workers] for row in results[objects, n]}
        if len(signatures) != 1:
            raise ValueError(f"unequal message work for {objects} objects")
    chosen = select(results, workers)
    with args.output.open("x", encoding="utf-8", newline="\n") as output:
        output.write("# Entity-state packing calibration. Re-run after hardware or build changes.\n")
        for (objects, n), rows in results.items():
            p95 = int(median(row[1] for row in rows))
            p99 = int(median(row[2] for row in rows))
            output.write(f"# {objects} objects, {n} workers, p95 {p95} ns, p99 {p99} ns\n")
        output.write("[runtime]\n")
        if chosen is None:
            output.write('mode = "sequential"\n')
        else:
            n, minimum, maximum = chosen
            output.write(f'mode = "fixed"\nworkers = {n}\n')
            output.write(f"packing_min_bytes = {minimum}\npacking_max_bytes = {maximum}\n")


if __name__ == "__main__":
    main()
