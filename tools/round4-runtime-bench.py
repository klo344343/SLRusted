"""Compare prebuilt runtime_session binaries; flag competing build and benchmark processes.

This harness measures simulated sessions, not real clients or per-thread CPU. Raw records
are intentionally kept outside the repository. Run with Python -I on Windows.
"""

import argparse
import ctypes
from ctypes import wintypes
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile
import threading
import time

TH32CS_SNAPPROCESS = 2
INVALID = ctypes.c_void_p(-1).value


class ProcessEntry(ctypes.Structure):
    _fields_ = [("size", wintypes.DWORD), ("usage", wintypes.DWORD),
                ("pid", wintypes.DWORD), ("heap", ctypes.c_size_t),
                ("module", wintypes.DWORD), ("threads", wintypes.DWORD),
                ("parent", wintypes.DWORD), ("priority", wintypes.LONG),
                ("flags", wintypes.DWORD), ("name", wintypes.WCHAR * 260)]


kernel = ctypes.WinDLL("kernel32", use_last_error=True)
kernel.CreateToolhelp32Snapshot.restype = wintypes.HANDLE
kernel.CreateToolhelp32Snapshot.argtypes = [wintypes.DWORD, wintypes.DWORD]
kernel.Process32FirstW.argtypes = [wintypes.HANDLE, ctypes.POINTER(ProcessEntry)]
kernel.Process32NextW.argtypes = [wintypes.HANDLE, ctypes.POINTER(ProcessEntry)]
kernel.CloseHandle.argtypes = [wintypes.HANDLE]
kernel.GetSystemTimes.argtypes = [ctypes.POINTER(wintypes.FILETIME)] * 3
kernel.GetProcessTimes.argtypes = [wintypes.HANDLE] + [ctypes.POINTER(wintypes.FILETIME)] * 4
COMPETITOR = re.compile(r"^(cargo|rustc|clippy-driver|link|lld-link|physics_bench|session_bench|runtime_session|round4-runtime-|slrusted|sl-bot|scpsl).*\.exe$", re.I)


def ns(value):
    return ((value.dwHighDateTime << 32) | value.dwLowDateTime) * 100


def system_busy_ns():
    idle, system, user = (wintypes.FILETIME() for _ in range(3))
    if not kernel.GetSystemTimes(ctypes.byref(idle), ctypes.byref(system), ctypes.byref(user)):
        raise OSError(ctypes.get_last_error(), "GetSystemTimes failed")
    return ns(system) + ns(user) - ns(idle)


def process_cpu_ns(handle):
    created, exited, system, user = (wintypes.FILETIME() for _ in range(4))
    if not kernel.GetProcessTimes(handle, *(ctypes.byref(value) for value in (created, exited, system, user))):
        raise OSError(ctypes.get_last_error(), "GetProcessTimes failed")
    return ns(system) + ns(user)


def competitors(own_pid):
    snapshot = kernel.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    if snapshot == INVALID:
        raise OSError(ctypes.get_last_error(), "process snapshot failed")
    found = set()
    try:
        entry = ProcessEntry()
        entry.size = ctypes.sizeof(entry)
        ok = kernel.Process32FirstW(snapshot, ctypes.byref(entry))
        while ok:
            if entry.pid != own_pid and COMPETITOR.match(entry.name):
                found.add(f"{entry.name}:{entry.pid}")
            ok = kernel.Process32NextW(snapshot, ctypes.byref(entry))
    finally:
        kernel.CloseHandle(snapshot)
    return found


def run(binary, args, env):
    found = competitors(0)
    if found:
        raise RuntimeError(f"competing processes before run: {sorted(found)}")
    stop = threading.Event()
    busy_start = system_busy_ns()
    start = time.perf_counter_ns()
    with tempfile.TemporaryFile() as output:
        process = subprocess.Popen([str(binary), *args], env=env, stdout=output,
                                   stderr=subprocess.STDOUT)
        def watch():
            try:
                while not stop.wait(0.2):
                    found.update(competitors(process.pid))
            except OSError as error:
                found.add(f"monitor error: {error}")
        watcher = threading.Thread(target=watch)
        watcher.start()
        try:
            code = process.wait()
        finally:
            stop.set()
            watcher.join()
        wall = time.perf_counter_ns() - start
        cpu = process_cpu_ns(int(process._handle))
        other_cpu = max(0, system_busy_ns() - busy_start - cpu)
        found.update(competitors(process.pid))
        output.seek(0)
        text = output.read().decode("utf-8", errors="replace")
    if code:
        raise RuntimeError(f"benchmark failed ({code}):\n{text[-3000:]}")
    line = next(line for line in text.splitlines() if line.startswith("load frame_with_send:"))
    quantiles = dict(re.findall(r"\b(p50|p95|p99|max) ([0-9.]+)", line))
    wire = re.search(r"PHASE load .*?mirror_bytes=(\d+)", text)
    runtime = next((line for line in text.splitlines()
                    if re.match(r"worker runtime .*?, \d+ total/", line)), "")
    actual_workers = re.search(r"worker runtime .*?, (\d+) total/", runtime)
    occupancy = re.search(r"worker occupied ns (\[[^]]*\]), elapsed (\d+) us, owner barrier (\d+) us", runtime)
    worker_occupancy = None
    owner_barrier_us = None
    if occupancy:
        elapsed_ns = max(1, int(occupancy[2]) * 1000)
        worker_occupancy = [value / elapsed_ns for value in json.loads(occupancy[1])]
        owner_barrier_us = int(occupancy[3])
    return {"wall_ns": wall, "process_cpu_ns": cpu, "other_cpu_ns_estimate": other_cpu,
            "quantiles_us": quantiles, "wire_bytes": int(wire[1]),
            "actual_workers": int(actual_workers[1]) if actual_workers else 0,
            "worker_occupied_wall_fraction": worker_occupancy,
            "owner_barrier_us": owner_barrier_us,
            "competing_processes": sorted(found), "runtime": runtime, "output": text}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--baseline", type=Path, required=True)
    parser.add_argument("--candidate", type=Path, required=True)
    parser.add_argument("--new-runtime", type=Path, required=True)
    parser.add_argument("--both", type=Path, required=True)
    parser.add_argument("--pool-candidate", type=Path,
                        help="optional binary with only the pool experiment enabled")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--repeat", type=int, default=3)
    parser.add_argument("--ticks", type=int, default=128)
    parser.add_argument("--max-background-cores", type=float, default=0.25,
                        help="abort above this estimated average background CPU usage")
    parser.add_argument("--rates", type=int, nargs="+", default=[120, 255])
    parser.add_argument("--players", type=int, nargs="+", default=[20, 100, 200])
    args = parser.parse_args()
    if (args.repeat < 1 or args.ticks < 1 or min(args.rates + args.players) < 1
            or args.max_background_cores < 0):
        parser.error("repeat, ticks, rates and players must be positive; background limit must be nonnegative")
    if not args.pool_candidate:
        parser.error("--pool-candidate is required")
    variants = [("baseline", args.baseline, 4, "fixed"),
                ("new", args.new_runtime, 4, "fixed"),
                ("runtime", args.candidate, 4, "fixed"),
                ("pool", args.pool_candidate, 4, "fixed"),
                ("both", args.both, 4, "fixed")]
    binaries = {binary.resolve(strict=True) for _, binary, _, _ in variants}
    hashes = {binary: hashlib.sha256(binary.read_bytes()).hexdigest() for binary in binaries}
    with args.out.open("x", encoding="utf-8") as output:
        for rate in args.rates:
            for players in args.players:
                cli = ["--scenario", "stress", "--physics", "--players", "1",
                       "--dummies", str(players), "--settle-ticks", str(rate),
                       "--tickrate", str(rate), "--ticks", str(args.ticks)]
                for repeat in range(-1, args.repeat):
                    ordered = variants if repeat % 2 else list(reversed(variants))
                    for name, binary, workers, mode in ordered:
                        env = dict(os.environ, SLRUSTED_BENCH_WORKERS=str(workers),
                                   SLRUSTED_BENCH_RAPIER_WORKERS="0",
                                   SLRUSTED_BENCH_MOTOR_MIN_PLAYERS="16",
                                   SLRUSTED_BENCH_MODE=mode)
                        env.pop("SLRUSTED_PROFILE_OUT", None)
                        resolved = binary.resolve(strict=True)
                        result = run(resolved, cli, env)
                        background = result["other_cpu_ns_estimate"] / max(1, result["wall_ns"])
                        row = {"rate": rate, "players": players, "repeat": repeat,
                               "variant": name, "requested_workers": workers,
                               "binary_sha256": hashes[resolved],
                               "background_cores_estimate": background, **result}
                        output.write(json.dumps(row) + "\n")
                        output.flush()
                        print(rate, players, repeat, name, result["quantiles_us"],
                              "contended=" + str(bool(result["competing_processes"])), flush=True)
                        if result["competing_processes"]:
                            raise RuntimeError("competing workload detected; discard this run")
                        if background > args.max_background_cores:
                            raise RuntimeError("background CPU exceeded the limit; discard this run")


if __name__ == "__main__":
    main()
