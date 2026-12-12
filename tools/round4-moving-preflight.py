"""Check real dispatch and replay signatures before a moving-Dummy timing series."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import runpy

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--baseline", type=Path, required=True)
parser.add_argument("--candidate", type=Path, required=True)
parser.add_argument("--out", type=Path, required=True)
args = parser.parse_args()
run = runpy.run_path(str(Path(__file__).with_name("round4-runtime-bench.py")))["run"]
variants = [("baseline", args.baseline.resolve(strict=True)),
            ("candidate", args.candidate.resolve(strict=True))]
hashes = {name: hashlib.sha256(path.read_bytes()).hexdigest() for name, path in variants}
with args.out.open("x", encoding="utf-8") as output:
    for rate in (120, 255):
        for count in (100, 200):
            for mode in ("fixed", "auto", "hybrid"):
                for name, binary in variants:
                    env = dict(os.environ, SLRUSTED_BENCH_WORKERS="4",
                               SLRUSTED_BENCH_RAPIER_WORKERS="0", SLRUSTED_BENCH_MODE=mode,
                               SLRUSTED_P1B_MOVING="1", SLRUSTED_BENCH_WALK_ONLY="1")
                    env.pop("SLRUSTED_BENCH_MOTOR_MIN_PLAYERS", None)
                    env.pop("SLRUSTED_PROFILE_OUT", None)
                    cli = ["--scenario", "stress", "--physics", "--players", "1",
                           "--dummies", str(count), "--settle-ticks", "16", "--ticks", "32",
                           "--tickrate", str(rate)]
                    row = run(binary, cli, env)
                    replay = re.findall(r"^REPLAY (\w+) state=(\w+) geometry=(\w+) wire=(\w+)",
                                        row["output"], re.MULTILINE)
                    jobs = re.search(r"(\d+) jobs executed", row["runtime"])
                    row.update(rate=rate, dummies=count, mode=mode, variant=name,
                               binary_sha256=hashes[name], replay=replay,
                               jobs=int(jobs[1]) if jobs else None)
                    output.write(json.dumps(row) + "\n")
                    output.flush()
                    print(rate, count, mode, name, "jobs", row["jobs"],
                          "contenders", row["competing_processes"], flush=True)
                    if row["competing_processes"]:
                        raise RuntimeError("concurrent build or benchmark detected")
