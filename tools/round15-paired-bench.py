"""Run isolated, alternating Round 1.5 benchmark pairs on Windows.

Uses prebuilt binaries and records raw output and process metrics. This does not prove
gameplay equivalence: checksums and counters are only workload diagnostics.
"""

import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
from ctypes import wintypes


class MemoryCounters(ctypes.Structure):
    _fields_ = [
        ("cb", wintypes.DWORD), ("PageFaultCount", wintypes.DWORD),
        ("PeakWorkingSetSize", ctypes.c_size_t), ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t), ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t), ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t), ("PeakPagefileUsage", ctypes.c_size_t),
    ]


kernel = ctypes.WinDLL("kernel32", use_last_error=True)
psapi = ctypes.WinDLL("psapi", use_last_error=True)
kernel.GetProcessTimes.argtypes = [wintypes.HANDLE] + [ctypes.POINTER(wintypes.FILETIME)] * 4
kernel.GetProcessTimes.restype = wintypes.BOOL
psapi.GetProcessMemoryInfo.argtypes = [wintypes.HANDLE, ctypes.POINTER(MemoryCounters), wintypes.DWORD]
psapi.GetProcessMemoryInfo.restype = wintypes.BOOL


def filetime(value):
    return ((value.dwHighDateTime << 32) | value.dwLowDateTime) * 100


def process_metrics(handle):
    created, exited, system, user = (wintypes.FILETIME() for _ in range(4))
    cpu = None
    if kernel.GetProcessTimes(handle, *(ctypes.byref(v) for v in (created, exited, system, user))):
        cpu = filetime(system) + filetime(user)
    memory = MemoryCounters()
    memory.cb = ctypes.sizeof(memory)
    rss = None
    peak = None
    if psapi.GetProcessMemoryInfo(handle, ctypes.byref(memory), memory.cb):
        rss = memory.WorkingSetSize
        peak = memory.PeakWorkingSetSize
    return cpu, rss, peak


def run(binary, args, env):
    with tempfile.TemporaryFile() as output:
        start = time.perf_counter_ns()
        process = subprocess.Popen([str(binary), *args], stdout=output, stderr=subprocess.STDOUT, env=env)
        cpu, peak_rss = None, 0
        while process.poll() is None:
            observed_cpu, rss, peak = process_metrics(int(process._handle))
            if observed_cpu is not None:
                cpu = observed_cpu
            peak_rss = max(peak_rss, rss or 0, peak or 0)
            time.sleep(0.01)
        observed_cpu, rss, peak = process_metrics(int(process._handle))
        if observed_cpu is not None:
            cpu = observed_cpu
        peak_rss = max(peak_rss, rss or 0, peak or 0)
        wall = time.perf_counter_ns() - start
        output.seek(0)
        text = output.read().decode("utf-8", errors="replace")
        return {"exit_code": process.returncode, "wall_ns": wall, "cpu_ns": cpu,
                "peak_rss_bytes": peak_rss or None, "output": text}


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--profile", type=Path, required=True)
    parser.add_argument("--nethost", type=Path, required=True)
    parser.add_argument("--baseline-managed", type=Path, required=True)
    parser.add_argument("--candidate-managed", type=Path, required=True)
    parser.add_argument("--repeat", type=int, default=5)
    parser.add_argument("--ticks", type=int, default=300)
    options = parser.parse_args()
    if options.repeat < 5 or options.ticks < 1:
        parser.error("at least five pairs and one tick are required")

    # Same executable source and data for each pair. Session timings exclude socket I/O.
    cases = []
    for players, pickups, scenario, physics in [
        (10, 0, "session", False), (20, 0, "session", False),
        (40, 0, "session", False), (20, 500, "session", False),
        (20, 1000, "session", False), (20, 0, "doors", False),
        (20, 0, "session", True),
    ]:
        args = ["--players", str(players), "--pickups", str(pickups), "--ticks", str(options.ticks), "--scenario", scenario]
        if physics:
            args.append("--physics")
        cases.append((f"session-{players}-{pickups}-{scenario}-physics{int(physics)}", "session_bench.exe", "session_bench.exe", args))
    for mode in ("idle", "active"):
        cases.append((f"state-{mode}", "round15_common_idle.exe", "round15_common_idle.exe", ["--doors", "200", "--ticks", str(options.ticks), "--scenario", mode]))
    for dirty in (0, 1, 10, 50, 100):
        for packed in (False, True):
            binary = "replication_compare_packed.exe" if packed else "replication_compare.exe"
            cases.append((f"replication-{'packed' if packed else 'owned'}-950-40-{dirty}", binary, binary, ["950", "40", str(dirty)]))
    for observers in (20, 50, 100):
        cases.append((f"replication-packed-950-{observers}-10", "replication_compare_packed.exe", "replication_compare_packed.exe", ["950", str(observers), "10"]))
    for label, args in (("visibility", ["950", "40", "10", "50", "0"]), ("churn", ["950", "40", "10", "0", "1"])):
        cases.append((f"replication-packed-{label}", "replication_compare_packed.exe", "replication_compare_packed.exe", args))
    cases.append(("physics-queries-dynamics", "physics_bench.exe", "round15_common_physics.exe", []))
    cases.append(("udp-loopback-burst", "round15_udp_burst.exe", "round15_udp_burst.exe", []))

    options.out.mkdir(parents=True, exist_ok=True)
    result_path = options.out / "paired-runs.jsonl"
    environment = os.environ.copy()
    for key in ("SLRUSTED_PROFILE_OUT", "SLRUSTED_PROFILE_COLLECT", "SLRUSTED_PROFILE_MAX_SAMPLES"):
        environment.pop(key, None)
    with result_path.open("w", encoding="utf-8") as results:
        for label, baseline_file, candidate_file, args in cases:
            binaries = {"A": options.baseline / baseline_file, "B": options.candidate / candidate_file}
            for binary in binaries.values():
                if not binary.is_file():
                    raise FileNotFoundError(binary)
            hashes = {side: sha(path) for side, path in binaries.items()}
            # A and B are warmed once, followed by at least five alternating paired runs.
            for pair in range(-1, options.repeat):
                order = ("A", "B") if pair % 2 == 0 else ("B", "A")
                for side in order:
                    result = run(binaries[side], args, environment)
                    record = {"case": label, "pair": pair, "side": side,
                              "binary": str(binaries[side]), "sha256": hashes[side], "args": args, **result}
                    results.write(json.dumps(record, ensure_ascii=False) + "\n")
                    results.flush()
                    print(f"{label} pair={pair} {side} exit={result['exit_code']}", flush=True)
                    if result["exit_code"] != 0:
                        raise RuntimeError(f"benchmark failed: {label} {side}; see {result_path}")

        for mode in ("inactive", "active"):
            label = f"profiling-session-20-{mode}"
            binaries = {"A": options.candidate / "session_bench.exe", "B": options.profile}
            hashes = {side: sha(path) for side, path in binaries.items()}
            args = ["--players", "20", "--pickups", "0", "--ticks", str(options.ticks), "--scenario", "session"]
            for pair in range(-1, options.repeat):
                order = ("A", "B") if pair % 2 == 0 else ("B", "A")
                for side in order:
                    env = environment.copy()
                    if side == "B" and mode == "active":
                        env["SLRUSTED_PROFILE_OUT"] = str(options.out / f"profile-{mode}-{pair}")
                        env["SLRUSTED_PROFILE_MAX_SAMPLES"] = "10000"
                    result = run(binaries[side], args, env)
                    if side == "B" and mode == "active":
                        report = Path(env["SLRUSTED_PROFILE_OUT"]) / "session-bench.json"
                        if not report.is_file():
                            raise RuntimeError(f"profiling report missing: {report}")
                        profile = json.loads(report.read_text(encoding="utf-8"))
                        result["profile_completeness"] = profile.get("completeness")
                        result["profile_report"] = str(report)
                    record = {"case": label, "pair": pair, "side": side,
                              "binary": str(binaries[side]), "sha256": hashes[side], "args": args, **result}
                    results.write(json.dumps(record, ensure_ascii=False) + "\n")
                    results.flush()
                    print(f"{label} pair={pair} {side} exit={result['exit_code']}", flush=True)
                    if result["exit_code"] != 0:
                        raise RuntimeError(f"benchmark failed: {label} {side}; see {result_path}")

        # This is a prototype FFI round-trip benchmark, not the production plugin event path.
        label = "slforge-prototype-ffi"
        binaries = {"A": options.baseline / "ffi-bench.exe", "B": options.candidate / "ffi-bench.exe"}
        managed = {"A": options.baseline_managed, "B": options.candidate_managed}
        hashes = {side: sha(path) for side, path in binaries.items()}
        for pair in range(-1, options.repeat):
            order = ("A", "B") if pair % 2 == 0 else ("B", "A")
            for side in order:
                args = [str(options.nethost), str(managed[side])]
                result = run(binaries[side], args, environment)
                record = {"case": label, "pair": pair, "side": side,
                          "binary": str(binaries[side]), "sha256": hashes[side], "args": args, **result}
                results.write(json.dumps(record, ensure_ascii=False) + "\n")
                results.flush()
                print(f"{label} pair={pair} {side} exit={result['exit_code']}", flush=True)
                if result["exit_code"] != 0:
                    raise RuntimeError(f"benchmark failed: {label} {side}; see {result_path}")


if __name__ == "__main__":
    main()
