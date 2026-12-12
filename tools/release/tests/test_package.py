"""Release packaging tests with synthetic files only.

Run: python -I tools/release/tests/test_package.py
"""

from __future__ import annotations

import importlib.util
import io
import os
import tarfile
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPT = Path(__file__).resolve().parents[1] / "package.py"
SPEC = importlib.util.spec_from_file_location("release_package", SCRIPT)
package = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(package)

sys.path.insert(0, str(SCRIPT.parent))
from verify import unpack


class PackageTests(unittest.TestCase):
    def test_release_preflight_forces_strict_mode_and_propagates_failure(self):
        with mock.patch.object(package.subprocess, "check_call", side_effect=RuntimeError("failure")) as call:
            with self.assertRaises(RuntimeError):
                package.require_release_fixtures()
        self.assertEqual(call.call_args.kwargs["env"]["SLRUSTED_STRICT_FIXTURES"], "1")
        self.assertIn("release_fixture_preflight", call.call_args.args[0])

    def test_skip_build_does_not_skip_release_preflight(self):
        with (mock.patch.object(sys, "argv", ["package.py", "--skip-build"]),
              mock.patch.object(package, "git_head", return_value="head"),
              mock.patch.object(package, "require_clean_source"),
              mock.patch.object(package, "source_epoch", return_value=0),
              mock.patch.object(package, "validate_output", return_value=Path("dist")),
              mock.patch.object(package.platform, "system", return_value="Linux"),
              mock.patch.object(package.platform, "machine", return_value="x86_64"),
              mock.patch.object(package, "run", return_value="host: x86_64-unknown-linux-gnu"),
              mock.patch.object(package, "require_release_fixtures", side_effect=RuntimeError("blocked")) as preflight):
            with self.assertRaisesRegex(RuntimeError, "blocked"):
                package.main()
        preflight.assert_called_once_with()

    def test_archive_is_independent_of_source_file_mtimes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            stage = root / "release"
            stage.mkdir()
            (stage / "slrusted").write_bytes(b"synthetic binary")
            (stage / "README.md").write_bytes(b"synthetic documentation\n")
            first, second = root / "first.zip", root / "second.zip"
            package.write_archive(stage, first, 1_700_000_000)
            os.utime(stage / "README.md", (1_600_000_000, 1_600_000_000))
            package.write_archive(stage, second, 1_700_000_000)
            self.assertEqual(first.read_bytes(), second.read_bytes())

    def test_existing_archive_cannot_be_overwritten_with_different_bytes(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            stage = root / "release"
            stage.mkdir()
            (stage / "README.md").write_text("synthetic", encoding="utf-8")
            archive = root / "release.zip"
            archive.write_bytes(b"existing artifact")
            with self.assertRaises(SystemExit):
                package.write_archive(stage, archive, 1_700_000_000)
            self.assertEqual(archive.read_bytes(), b"existing artifact")

    def test_linux_archive_has_stable_bytes_and_executable_launch_files(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            stage = root / "release"
            stage.mkdir()
            binary = stage / "slrusted"
            binary.write_bytes(b"synthetic ELF")
            (stage / "start-server.sh").write_bytes(b"#!/bin/sh\n")
            (stage / "slrusted.service").write_bytes(b"[Service]\n")
            first, second = root / "first.tar.gz", root / "second.tar.gz"
            package.write_archive(stage, first, 1_700_000_000)
            os.utime(binary, (1_600_000_000, 1_600_000_000))
            package.write_archive(stage, second, 1_700_000_000)
            self.assertEqual(first.read_bytes(), second.read_bytes())
            with tarfile.open(first) as archive:
                self.assertEqual(archive.getmember("release/slrusted").mode, 0o755)
                self.assertEqual(archive.getmember("release/start-server.sh").mode, 0o755)
                self.assertEqual(archive.getmember("release/slrusted.service").mode, 0o644)

    def test_linux_unpack_requires_executable_tar_members(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive = root / "release.tar.gz"
            with tarfile.open(archive, "w:gz") as writer:
                for name, mode in (("slrusted", 0o755), ("start-server.sh", 0o644)):
                    member = tarfile.TarInfo(f"release/{name}")
                    member.mode = mode
                    member.size = 1
                    writer.addfile(member, io.BytesIO(b"x"))
            with self.assertRaisesRegex(SystemExit, "executable archive permissions"):
                unpack(archive, root / "unpacked", "release")

    def test_archive_inside_stage_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            stage = Path(tmp) / "release"
            stage.mkdir()
            with self.assertRaises(SystemExit):
                package.write_archive(stage, stage / "release.zip", 1_700_000_000)

    def test_uncommitted_files_are_rejected(self):
        with mock.patch.object(package, "git_dirty", return_value=True):
            with self.assertRaises(SystemExit):
                package.require_clean_source("synthetic-head")

    def test_source_head_must_not_change_during_packaging(self):
        with mock.patch.object(package, "git_dirty", return_value=False), mock.patch.object(
            package, "git_head", return_value="another-head"
        ):
            with self.assertRaises(SystemExit):
                package.require_clean_source("synthetic-head")

    def test_output_in_data_world_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            with self.assertRaises(SystemExit):
                package.validate_output(Path(tmp) / "data" / "world" / "releases")

    def test_forbidden_file_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            stage = Path(tmp)
            (stage / "schema.json").write_text("{}", encoding="utf-8")
            with self.assertRaises(SystemExit):
                package.check_no_forbidden(stage)

    def test_forbidden_file_check_is_case_insensitive(self):
        with tempfile.TemporaryDirectory() as tmp:
            stage = Path(tmp)
            (stage / "SCHEMA.JSON").write_text("{}", encoding="utf-8")
            with self.assertRaises(SystemExit):
                package.check_no_forbidden(stage)

    def test_invalid_source_epoch_is_rejected(self):
        with mock.patch.dict(os.environ, {"SOURCE_DATE_EPOCH": "not-a-timestamp"}):
            with self.assertRaises(SystemExit):
                package.source_epoch()

    def test_source_epoch_override_is_used(self):
        with mock.patch.dict(os.environ, {"SOURCE_DATE_EPOCH": "1700000000"}):
            self.assertEqual(package.source_epoch(), 1_700_000_000)


if __name__ == "__main__":
    unittest.main(verbosity=2)
