"""Round 3 live loopback samples. All owned servers receive the quit command."""

import argparse
import json
import math
from pathlib import Path
import runpy
import socket
import subprocess
import time
from urllib.request import urlopen

def parse_args():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data", type=Path, required=True)
    parser.add_argument("--server", type=Path, required=True)
    parser.add_argument("--bot", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--suite", choices=("all", "cadence", "dummies"), default="all")
    parser.add_argument("--repeat", type=int, default=3)
    args = parser.parse_args()
    if args.repeat < 1:
        parser.error("--repeat must be positive")
    return args


prefix = "slrusted_"
tick = prefix + "game_tick_seconds"


def port(kind):
    with socket.socket(socket.AF_INET, kind) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def progress(path, marker, process, timeout=20):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if marker in path.read_text(encoding="utf-8", errors="replace"):
            return
        if process.poll() is not None:
            raise RuntimeError(f"{process.args[0]} exited with {process.returncode}")
        time.sleep(.1)
    raise TimeoutError(marker)


def measure(metrics, phase, seconds):
    t0, start, (cpu0, rss0, _) = metrics()
    time.sleep(seconds)
    t1, finish, (cpu1, rss1, peak) = metrics()
    elapsed = t1 - t0
    count = int(finish[tick + "_count"] - start[tick + "_count"])
    buckets = []
    for key in finish:
        if key.startswith(tick + "_bucket"):
            limit = float(key.partition('le="')[2].split('"')[0])
            buckets.append((limit, finish[key] - start[key]))
    return dict(phase=phase, seconds=elapsed, ticks=count, tps=count / elapsed,
                histogram_ms=[min(limit for limit, n in buckets if n >= math.ceil(count * p)) * 1e3
                              if count else None for p in (.50, .95, .99)],
                cpu_ms=(cpu1 - cpu0) / 1e6, rss_start=rss0, rss_end=rss1, peak_rss=peak,
                end_gauges={key: finish[prefix + key] for key in
                            ("net_objects", "active_connections", "reliable_queue_bytes",
                             "reliable_queue_overflows_total", "bytes_sent_total")})


def scenario(args, process_metrics, rate, run, churn=False, parallel=False):
    sample = args.out / f"{rate}-{run}"
    sample.mkdir()
    cfg = sample / "server.toml"
    tcp, udp = port(socket.SOCK_STREAM), port(socket.SOCK_DGRAM)
    runtime = '\n[runtime]\nmode = "fixed"\nworkers = 2\nrapier_workers = 2\n' if parallel else ""
    cfg.write_text(f"""
[admin]
app_folder = {json.dumps(str(sample / 'app'))}
[idle]
idle_mode_enabled = {str(churn).lower()}
idle_mode_time = 1000
idle_mode_preauth_time = 1000
[metrics]
enabled = true
prometheus_bind = "127.0.0.1:{tcp}"
report_interval = 0
{runtime}""", encoding="utf-8")
    log_path = sample / "server.log"
    with log_path.open("w", encoding="utf-8") as log:
        server = subprocess.Popen([str(args.server), "--offline", "--bind", "127.0.0.1",
                                   "--port", str(udp), "--config", str(cfg), "--data", str(args.data),
                                   "--seed", "12345", "--tickrate", str(rate)],
                                  stdin=subprocess.PIPE, stdout=log, stderr=subprocess.STDOUT,
                                  text=True)

        def command(line):
            server.stdin.write(line + "\n")
            server.stdin.flush()

        raw_metrics = sample / "metrics.prom"
        def metrics():
            with urlopen(f"http://127.0.0.1:{tcp}/metrics", timeout=5) as response:
                raw = response.read().decode("utf-8")
            snapshot = {key: float(value) for key, value in
                        (line.rsplit(" ", 1) for line in raw.splitlines()
                         if line.startswith(prefix))}
            with raw_metrics.open("a", encoding="utf-8") as snapshots:
                snapshots.write(raw + "\n")
            return time.perf_counter(), snapshot, process_metrics(int(server._handle))

        def connect(name, duration):
            with (sample / f"{name}.log").open("w", encoding="utf-8") as log:
                return subprocess.Popen([str(args.bot), "join", "--data", str(args.data),
                                         "--seed", "12345", "--server", f"127.0.0.1:{udp}",
                                         "--nick", name, "--seconds", str(duration)],
                                         stdout=log, stderr=subprocess.STDOUT)

        def wait_until(predicate, timeout=30):
            deadline = time.monotonic() + timeout
            while time.monotonic() < deadline:
                if predicate(metrics()[1]):
                    return
                time.sleep(0.2)
            raise TimeoutError("expected server state did not arrive")

        rows = []
        try:
            progress(log_path, "door panels:", server)
            if not churn:
                rows.append(measure(metrics, "empty-active", 3))
            else:
                progress(log_path, "Server has entered the idle mode.", server)
                rows.append(measure(metrics, "idle", 2))
                observer = connect("round3-first", 32)
                wait_until(lambda m: m[prefix + "active_connections"] == 1
                                      and m[prefix + "players"] >= 2)
                base_objects = metrics()[1][prefix + "net_objects"]
                rows.append(measure(metrics, "dummy-0", 2))
                old = 0
                for count in (50, 100, 200, 500):
                    command("".join(f"/dummies spawn bench-{index}\n" for index in range(old, count - 1))
                            + f"/dummies spawn bench-{count - 1}")
                    wait_until(lambda m: m[prefix + "net_objects"] >= base_objects + count)
                    time.sleep(.5)
                    rows.append(measure(metrics, f"dummy-{count}", 2))
                    old = count
                command("/dummies destroy all")
                wait_until(lambda m: m[prefix + "net_objects"] <= base_objects)
                rows.append(measure(metrics, "removed", 3))
                first_exit = observer.wait(timeout=45)
                wait_until(lambda m: m[prefix + "active_connections"] == 0)
                second = connect("round3-reconnect", 4)
                wait_until(lambda m: m[prefix + "active_connections"] == 1
                                      and m[prefix + "players"] >= 2)
                rows.append(measure(metrics, "reconnected", 2))
                second_exit = second.wait(timeout=12)
                (sample / "bot-exits.json").write_text(json.dumps([first_exit, second_exit]), encoding="utf-8")
        finally:
            if server.poll() is None:
                command("quit")
                server.wait(timeout=15)
            (sample / "rows.json").write_text(json.dumps(rows, indent=2), encoding="utf-8")
        print(f'{rate} {run}: {len(rows)} windows', flush=True)


def main():
    args = parse_args()
    args.data = args.data.resolve(strict=True)
    args.server = args.server.resolve(strict=True)
    args.bot = args.bot.resolve(strict=True)
    args.out = args.out.resolve()
    args.out.mkdir(parents=True, exist_ok=False)
    bench = Path(__file__).with_name("round15-paired-bench.py")
    process_metrics = runpy.run_path(str(bench))["process_metrics"]
    if args.suite in ("all", "cadence"):
        for target in (60, 120, 128, 200, 255):
            for rep in range(args.repeat):
                scenario(args, process_metrics, target, rep)
    if args.suite in ("all", "dummies"):
        for rep in range(args.repeat):
            modes = (False, True) if rep % 2 == 0 else (True, False)
            for parallel in modes:
                label = "dummy-fixed" if parallel else "dummy-seq"
                scenario(args, process_metrics, 255, f"{label}-{rep}",
                         churn=True, parallel=parallel)


if __name__ == "__main__":
    main()
