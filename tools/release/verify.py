#!/usr/bin/env python3
"""Verify release archives and run native smoke tests with optional private data."""

import argparse
import json
import os
import queue
import re
import shutil
import signal
import socket
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import zipfile
from pathlib import Path, PurePosixPath

# Running Python with -I removes the script directory from imports.
sys.path.insert(0, str(Path(__file__).resolve().parent))
from package import PLATFORMS, check_no_forbidden, sha256, write_json


def describe(path: Path) -> dict:
    return {"name": path.name, "size": path.stat().st_size, "sha256": sha256(path)}


def unpack(archive: Path, destination: Path, root: str) -> Path:
    def check(names: list[str]) -> None:
        normalized = [name.casefold() for name in names]
        if len(set(normalized)) != len(names):
            raise SystemExit("duplicate archive paths")
        for name in names:
            parts = PurePosixPath(name).parts
            if (len(parts) < 2 or parts[0] != root or name != "/".join(parts)
                    or any(part in (".", "..") or not re.fullmatch(r"[a-zA-Z0-9._+-]+", part)
                           for part in parts)):
                raise SystemExit(f"unsafe archive member: {name}")

    if archive.suffix == ".zip":
        with zipfile.ZipFile(archive) as source:
            check(source.namelist())
            if any(info.is_dir() or info.external_attr >> 28 != 8 for info in source.infolist()):
                raise SystemExit("ZIP contains a non-regular file")
            source.extractall(destination)
    else:
        with tarfile.open(archive, "r:gz") as source:
            members = source.getmembers()
            check([member.name for member in members])
            if any(not member.isfile() or member.mode not in (0o644, 0o755) for member in members):
                raise SystemExit("tar contains a non-regular file or unsupported mode")
            modes = {member.name: member.mode for member in members}
            if any(modes.get(f"{root}/{name}") != 0o755 for name in ("slrusted", "start-server.sh")):
                raise SystemExit("Linux launch files lack executable archive permissions")
            source.extractall(destination, filter="data")
    return destination / root


def verify(archive: Path, manifest_file: Path, destination: Path) -> tuple[dict, Path]:
    manifest = json.loads(manifest_file.read_text(encoding="utf-8"))
    platform = next((p for p in PLATFORMS.values() if p[1] == manifest["target"]), None)
    if platform is None:
        raise SystemExit("unknown release target")
    os_name, _, suffix = platform
    version = manifest["version"]
    root = f"SLRusted-v{version}-{os_name}-x86_64"
    if (archive.name != root + suffix or manifest["archive"] != describe(archive)
            or manifest["build_method"] != "cargo_build_locked"):
        raise SystemExit("archive name, digest or provenance differs from the release manifest")
    stage = unpack(archive, destination, root)
    check_no_forbidden(stage)
    binary = "slrusted.exe" if os_name == "windows" else "slrusted"
    launchers = {"start-server.cmd"} if os_name == "windows" else {"start-server.sh", "slrusted.service"}
    expected = launchers | {
        binary, "CHANGELOG.md", "LICENSE-NOTICE.txt", "REQUIRED-LOCAL-FILES.txt",
        "THIRD-PARTY-NOTICES", "release-manifest.json", "slrusted.example.toml",
        "alpha-install.md", "alpha-known-issues.md", "alpha-qa.md", "alpha-release-notes.md",
        "vanilla-configuration.md", "slforge-installation.md",
    }
    if {path.name for path in stage.iterdir()} != expected:
        raise SystemExit("unexpected release file list")
    inner = json.loads((stage / "release-manifest.json").read_text(encoding="utf-8"))
    if inner != {key: value for key, value in manifest.items() if key != "archive"}:
        raise SystemExit("inner and outer manifests differ")
    if describe(stage / binary) != inner["binary"]:
        raise SystemExit("binary digest differs from the release manifest")
    if os_name == "linux" and b"\r" in (stage / "start-server.sh").read_bytes():
        raise SystemExit("Linux launcher requires LF line endings")
    return manifest, stage


def smoke(stage: Path, manifest: dict, data: Path | None, shutdown: str) -> None:
    binary = stage / manifest["binary"]["name"]
    actual = subprocess.check_output([binary, "--version"], cwd=stage, text=True).strip()
    expected = f"slrusted {manifest['version']} ({manifest['git_commit']})"
    if actual != expected:
        raise SystemExit("running archive binary returned an unexpected version")
    print(actual)
    if data is None:
        return
    for folder in ("schema", "world"):
        shutil.copytree(data / folder, stage / "data" / folder)
    shutil.copyfile(stage / "slrusted.example.toml", stage / "slrusted.toml")
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as probe:
        probe.bind(("127.0.0.1", 0))
        port = probe.getsockname()[1]
    launcher = (["cmd.exe", "/d", "/c", "start-server.cmd"] if os.name == "nt"
                else ["./start-server.sh"])
    args = [*launcher, "-stdout", "--port", str(port), "--seed", "12345"]
    process = subprocess.Popen(args, cwd=stage, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                               stderr=subprocess.STDOUT, text=True, errors="replace")
    lines: queue.Queue = queue.Queue()

    def read_output() -> None:
        for line in process.stdout:
            lines.put(line)
        lines.put(None)

    threading.Thread(target=read_output, daemon=True).start()
    transcript = []
    try:
        deadline = time.monotonic() + 60
        while True:
            line = lines.get(timeout=max(0.01, deadline - time.monotonic()))
            if line is None:
                raise SystemExit("archive server exited before binding")
            transcript.append(line)
            if f"listening on UDP 127.0.0.1:{port} " in line:
                break
        if not any("offline mode:" in line for line in transcript):
            raise SystemExit("archive server did not start in offline mode")
        if not any("generated 101 rooms" in line for line in transcript):
            raise SystemExit("archive server did not load the reference facility")
        if shutdown == "quit":
            process.stdin.write("quit\n")
            process.stdin.flush()
        else:
            process.send_signal(getattr(signal, shutdown))
        deadline = time.monotonic() + 15
        while (line := lines.get(timeout=max(0.01, deadline - time.monotonic()))) is not None:
            transcript.append(line)
        if process.wait(timeout=2) or not any("Shutting down the server" in line for line in transcript):
            raise SystemExit("archive server did not shut down cleanly")
        print(f"Offline 14.2.9 facility, IPv4 UDP {port}, clean {shutdown}")
    except (SystemExit, queue.Empty, subprocess.TimeoutExpired) as error:
        print("".join(transcript), file=sys.stderr)
        raise SystemExit(f"archive smoke failed: {error}") from error
    finally:
        if process.poll() is None:
            process.terminate()
            process.wait(timeout=15)


def main() -> None:
    parser = argparse.ArgumentParser()
    subcommands = parser.add_subparsers(dest="command", required=True)
    inspect = subcommands.add_parser("smoke")
    inspect.add_argument("archive", type=Path)
    inspect.add_argument("manifest", type=Path)
    inspect.add_argument("--data", type=Path)
    inspect.add_argument("--shutdown", choices=("quit", "SIGTERM", "SIGINT"), default="quit")
    combine = subcommands.add_parser("combine")
    combine.add_argument("directory", type=Path)
    combine.add_argument("--version", required=True)
    combine.add_argument("--commit", required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        destination = Path(tmp)
        if args.command == "smoke":
            manifest, stage = verify(args.archive, args.manifest, destination)
            smoke(stage, manifest, args.data.resolve(strict=True) if args.data else None, args.shutdown)
            return
        packages = []
        for os_name, _, suffix in PLATFORMS.values():
            stem = f"SLRusted-v{args.version}-{os_name}-x86_64"
            manifest, _ = verify(args.directory / (stem + suffix),
                                 args.directory / (stem + ".json"), destination)
            if manifest["version"] != args.version or manifest["git_commit"] != args.commit:
                raise SystemExit("package source or version differs from the release")
            packages.append(manifest)
        write_json(args.directory / "release-manifest.json",
                   {"version": args.version, "git_commit": args.commit, "packages": packages})
        with (args.directory / "SHA256SUMS.txt").open("x", encoding="utf-8", newline="\n") as f:
            for package in packages:
                archive = package["archive"]
                f.write(f"{archive['sha256']}  {archive['name']}\n")


if __name__ == "__main__":
    main()
