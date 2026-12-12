#!/usr/bin/env python3
"""Local release packaging for SLRusted.

Builds or reuses a release binary and assembles a distribution archive with source and
binary metadata. A reused binary is explicitly unverified. It NEVER includes data/ (closed
Northwood assets), the Central
Server key, or any cached key, and it checks for their absence before writing the archive.

This script does not publish anything. It only produces a local archive for the owner to
inspect and distribute at their discretion.

Usage:
    python -I tools/release/package.py [--out DIR] [--skip-build]

Requires: git, cargo, python 3.10+. Run from the repository root.
"""

from __future__ import annotations

import argparse
import gzip
import hashlib
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DIST_FILES = ROOT / "tools" / "release" / "assets"
PLATFORMS = {
    "Windows": ("windows", "x86_64-pc-windows-msvc", ".zip"),
    "Linux": ("linux", "x86_64-unknown-linux-gnu", ".tar.gz"),
}
EXECUTABLES = {"slrusted", "slrusted.exe", "start-server.sh"}

# Files that must never enter a release archive (closed assets, secrets, local config).
FORBIDDEN_PARTS = ("data", "AppData", "slrusted.toml")
FORBIDDEN_NAMES = (
    "central_token_key.json",
    "schema.json",  # contains the Central Server master key
    "items.json",
    "identities.json",
    "colliders.json",
    "mapgen.json",
    "roles.json",
    "hitbox_poses.json",
)
# Required user-generated files, listed in the archive's README so the owner knows what to
# generate locally (they are NOT shipped).
REQUIRED_LOCAL_FILES = [
    "data/schema/schema.json",
    "data/world/identities.json",
    "data/world/mapgen.json",
    "data/world/colliders.json",
    "data/world/items.json",
    "data/world/roles.json",
    "data/world/elevators.json",
]


def run(*args: str) -> str:
    return subprocess.check_output(args, cwd=ROOT, text=True).strip()


def git_head() -> str:
    return run("git", "rev-parse", "HEAD")


def git_dirty() -> bool:
    return bool(run("git", "status", "--porcelain"))


def require_clean_source(head: str) -> None:
    if git_dirty():
        raise SystemExit("refusing to package an uncommitted or untracked working tree")
    if git_head() != head:
        raise SystemExit("refusing to package: Git HEAD changed during the build")


def require_release_fixtures() -> None:
    """The standard packager always executes the release fixture preflight."""
    env = os.environ.copy()
    env["SLRUSTED_STRICT_FIXTURES"] = "1"
    subprocess.check_call(
        ["cargo", "test", "--locked", "-p", "sl-proto", "--test",
         "release_fixture_preflight", "--jobs", "2", "--",
         "strict_release_workspace_fixtures", "--exact"],
        cwd=ROOT, env=env,
    )


def validate_output(path: Path) -> Path:
    output = path.resolve()
    if any(part.casefold() == "data" for part in output.parts):
        raise SystemExit("refusing to write a release inside a data directory")
    return output


def source_epoch() -> int:
    raw = os.environ.get("SOURCE_DATE_EPOCH")
    if raw is None:
        raw = run("git", "show", "-s", "--format=%ct", "HEAD")
    try:
        epoch = int(raw)
        date = datetime.fromtimestamp(epoch, timezone.utc)
    except (ValueError, OverflowError, OSError) as error:
        raise SystemExit("invalid SOURCE_DATE_EPOCH or Git commit timestamp") from error
    if not 1980 <= date.year <= 2107:
        raise SystemExit("source timestamp is outside the ZIP date range (1980–2107)")
    return epoch


def sha256(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def binary_name() -> str:
    return "slrusted.exe" if platform.system() == "Windows" else "slrusted"


def check_no_forbidden(stage: Path) -> None:
    for p in stage.rglob("*"):
        rel = p.relative_to(stage)
        parts = rel.parts
        if p.is_symlink():
            raise SystemExit(f"refusing to package a symbolic link: {rel}")
        if any(part.casefold() in {name.casefold() for name in FORBIDDEN_PARTS} for part in parts):
            raise SystemExit(f"refusing to package forbidden path: {rel}")
        if p.name.casefold() in {name.casefold() for name in FORBIDDEN_NAMES}:
            raise SystemExit(f"refusing to package forbidden file: {rel}")
        # Scan text files for an accidental PEM private key.
        if p.is_file() and p.suffix.casefold() in (".txt", ".md", ".toml", ".json", ".pem"):
            text = p.read_text(errors="ignore")
            if re.search(r"-----BEGIN (?:[A-Z]+ )*PRIVATE KEY-----", text):
                raise SystemExit(f"refusing to package a private key in: {rel}")


def write_archive(stage: Path, archive: Path, epoch: int) -> None:
    """Write stable entry order, timestamps and permissions; never overwrite an artifact."""
    date = datetime.fromtimestamp(epoch, timezone.utc)
    if not 1980 <= date.year <= 2107:
        raise SystemExit("source timestamp is outside the ZIP date range (1980–2107)")
    check_no_forbidden(stage)
    if archive.resolve().is_relative_to(stage.resolve()):
        raise SystemExit("refusing to write an archive inside its own staging directory")
    if archive.exists() or archive.is_symlink():
        raise SystemExit(f"refusing to overwrite existing archive: {archive}")
    entries = [p for p in sorted(stage.rglob("*")) if p.is_file()]
    with archive.open("xb") as output:
        if archive.name.endswith(".tar.gz"):
            with gzip.GzipFile(fileobj=output, filename="", mode="wb", mtime=epoch) as gz:
                with tarfile.open(fileobj=gz, mode="w") as tar:
                    for p in entries:
                        info = tarfile.TarInfo(p.relative_to(stage.parent).as_posix())
                        info.mtime = epoch
                        info.mode = 0o755 if p.name in EXECUTABLES else 0o644
                        info.size = p.stat().st_size
                        with p.open("rb") as source:
                            tar.addfile(info, source)
            return
        timestamp = (date.year, date.month, date.day, date.hour, date.minute, date.second)
        with zipfile.ZipFile(output, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as z:
            for p in entries:
                info = zipfile.ZipInfo(p.relative_to(stage.parent).as_posix(), timestamp)
                info.create_system = 3
                mode = 0o755 if p.name in EXECUTABLES else 0o644
                info.external_attr = (0o100000 | mode) << 16
                z.writestr(info, p.read_bytes(), compress_type=zipfile.ZIP_DEFLATED, compresslevel=9)


def copy_file(source: Path, destination: Path) -> None:
    if source.is_symlink() or not source.is_file():
        raise SystemExit(f"refusing to stage a non-regular file: {source}")
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(source, destination)


def write_json(path: Path, value: dict) -> None:
    with path.open("x", encoding="utf-8", newline="\n") as f:
        json.dump(value, f, indent=2, sort_keys=True)
        f.write("\n")


def stage_dependency_notices(stage: Path, metadata: dict, server_id: str) -> None:
    dependencies = {node["id"]: node["dependencies"] for node in metadata["resolve"]["nodes"]}
    pending = [server_id]
    reachable = set()
    while pending:
        package_id = pending.pop()
        if package_id not in reachable:
            reachable.add(package_id)
            pending.extend(dependencies[package_id])
    notices = stage / "THIRD-PARTY-NOTICES"
    notices.mkdir()
    summary = []
    for package in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
        if package["id"] not in reachable or not package["source"]:
            continue
        name = f'{package["name"]}-{package["version"]}'
        folder = Path(package["manifest_path"]).parent
        declared = package["license_file"]
        files = {
            entry for entry in folder.iterdir()
            if entry.is_file()
            and re.match(r"^(LICEN[CS]E|COPYING|COPYRIGHT|NOTICE|UNLICENSE)(?:$|[-_.])",
                         entry.name, re.IGNORECASE)
        }
        if declared:
            files.add(folder / declared)
        summary.append(f'{name}: {package["license"] or declared or "see upstream package"}')
        for source in sorted(files):
            copy_file(source, notices / name / source.name)
    (notices / "INDEX.txt").write_text("\n".join(summary) + "\n", encoding="utf-8", newline="\n")


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=str(ROOT / "dist"))
    ap.add_argument("--skip-build", action="store_true")
    args = ap.parse_args()

    head = git_head()
    require_clean_source(head)
    epoch = source_epoch()
    out = validate_output(Path(args.out))
    system = platform.system()
    if system not in PLATFORMS or platform.machine().lower() not in ("amd64", "x86_64"):
        raise SystemExit("release packaging requires a supported native x86_64 host")
    os_name, target, suffix = PLATFORMS[system]
    if run("rustc", "-vV").splitlines().count(f"host: {target}") != 1:
        raise SystemExit(f"expected a native Rust toolchain for {target}")
    build = ["cargo", "build", "--locked", "--release", "-p", "slrusted", "--jobs", "2"]
    if not args.skip_build:
        subprocess.check_call(build, cwd=ROOT)
    require_release_fixtures()
    require_clean_source(head)
    metadata = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1",
                              "--filter-platform", target))
    server = next(p for p in metadata["packages"] if p["name"] == "slrusted")
    pkg_version = server["version"]
    binary = Path(metadata["target_directory"]) / "release" / binary_name()
    version = subprocess.check_output([binary, "--version"], text=True).strip()
    if version != f"slrusted {pkg_version} ({head})":
        raise SystemExit("release binary version or Git commit does not match the clean checkout")
    timestamp = datetime.fromtimestamp(epoch, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    name = f"SLRusted-v{pkg_version}-{os_name}-x86_64"
    if args.skip_build:
        name += "-unverified"
    archive = out / (name + suffix)
    sidecar = out / (name + ".json")
    for path in (archive, sidecar):
        if path.exists() or path.is_symlink():
            raise SystemExit(f"refusing to overwrite an existing artifact: {path}")

    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as tmp:
        stage = Path(tmp) / name
        stage.mkdir()
        copy_file(binary, stage / binary_name())
        launchers = ("start-server.cmd",) if system == "Windows" else ("start-server.sh", "slrusted.service")
        for filename in (*launchers, "slrusted.example.toml", "LICENSE-NOTICE.txt"):
            copy_file(DIST_FILES / filename, stage / filename)
        copy_file(ROOT / "CHANGELOG.md", stage / "CHANGELOG.md")
        for doc in (
            "alpha-install.md", "alpha-known-issues.md", "alpha-qa.md", "alpha-release-notes.md",
            "vanilla-configuration.md", "slforge-installation.md",
        ):
            copy_file(ROOT / "docs" / doc, stage / doc)
        stage_dependency_notices(stage, metadata, server["id"])
        manifest = {
            "version": pkg_version,
            "git_commit": head,
            "target": target,
            "source_date_utc": timestamp,
            "rust": run("rustc", "--version"),
            "build_method": "existing_binary_unverified" if args.skip_build else "cargo_build_locked",
            "binary": {"name": binary.name, "size": binary.stat().st_size,
                       "sha256": sha256(stage / binary_name())},
        }
        write_json(stage / "release-manifest.json", manifest)
        (stage / "REQUIRED-LOCAL-FILES.txt").write_text(
            "Generate these locally from your own game copy (see alpha-install.md).\n"
            "Keep them private:\n\n"
            + "\n".join(REQUIRED_LOCAL_FILES)
            + "\n", encoding="utf-8", newline="\n"
        )
        require_clean_source(head)
        write_archive(stage, archive, epoch)
        manifest["archive"] = {"name": archive.name, "size": archive.stat().st_size,
                               "sha256": sha256(archive)}
        write_json(sidecar, manifest)
        print(f"packaged {archive}")
        print(f"sha256   {manifest['archive']['sha256']}")


if __name__ == "__main__":
    main()
