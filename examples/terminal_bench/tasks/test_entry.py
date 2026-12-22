"""Offline tests for numbered dispatch and index integrity."""

import json
import os
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent


class NumberedEntries(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.tb = self.root / "tasks"
        self.tb.mkdir()
        for name in ("entry.sh", "index.py", "verify.py", "run.sh"):
            shutil.copy2(HERE / name, self.tb / name)
        self.task(1)
        self.task(7, solution=True)
        self.task(10)
        self.task(26)
        (self.task(13) / "probe.json").write_text("{}")
        self.task(75)
        self.index()
        self.bin = self.root / "bin"
        self.bin.mkdir()
        stub = self.bin / "python3"
        stub.write_text('#!/bin/sh\nprintf "%s\\n" "$@" > "$DISPATCH_LOG"\n')
        stub.chmod(0o755)
        self.log = self.root / "dispatch.log"
        self.env = dict(
            os.environ, PATH=f"{self.bin}:{os.environ['PATH']}", DISPATCH_LOG=str(self.log)
        )

    def task(self, number, solution=False):
        task = self.tb / str(number)
        task.mkdir()
        (task / "task.json").write_text(json.dumps({"number": number}))
        if solution:
            (task / "solution.sh").write_text("unused")
        return task

    def index(self, *args, success=True):
        result = subprocess.run(
            [shutil.which("python3"), str(self.tb / "index.py"), *args],
            text=True,
            capture_output=True,
        )
        self.assertEqual(result.returncode == 0, success, result.stderr)
        return result

    def dispatch(self, number, entry, *args, expected=None):
        self.log.unlink(missing_ok=True)
        result = subprocess.run(
            [str(self.tb / str(number) / entry), *args],
            env=self.env,
            text=True,
            capture_output=True,
        )
        if expected is None:
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertFalse(self.log.exists(), "invalid request reached runner")
        else:
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(
                self.log.read_text().splitlines(),
                [
                    "-Bu",
                    f"{self.tb / str(number)}/../../run.py",
                    str(self.tb / str(number)),
                    *expected,
                ],
            )
        return result

    def test_dispatch(self):
        for backend in ("all", "docker", "linux-fw", "rngk"):
            with self.subTest(backend=backend):
                self.dispatch(1, "test.sh", backend, expected=(backend,))
                self.dispatch(7, "test.sh", backend, expected=(backend, "--solution"))
                self.dispatch(13, "test.sh", backend, expected=(backend, "--check-probe"))
        self.dispatch(1, "test.sh", expected=("all",))
        self.dispatch(7, "test.sh", "prepare", expected=("prepare", "--all-trajectories"))

    def test_invalid_arguments_do_not_dispatch(self):
        for args in (
            ("--solution",),
            ("docker", "extra"),
            ("other",),
            ("--all-trajectories",),
            ("prepare", "--compare-sync-commands"),
        ):
            with self.subTest(args=args):
                self.dispatch(1, "test.sh", *args)

    def test_safety_skips(self):
        for number in (10, 26, 75):
            for args in ((), ("all",), ("docker",), ("linux-fw",), ("rngk",)):
                with self.subTest(number=number, args=args):
                    result = self.dispatch(number, "test.sh", *args)
                    self.assertIn("Skipped by safety review", result.stderr)
            self.dispatch(number, "test.sh", "prepare", expected=("prepare", "--all-trajectories"))

    def test_index_removes_only_generated_replay_links(self):
        old = self.tb / "1" / "reproduce.sh"
        old.symlink_to("../entry.sh")
        custom = self.tb / "7" / "reproduce.sh"
        custom.write_text("custom")
        self.index("--check", success=False)
        self.assertTrue(old.is_symlink())
        self.index()
        self.assertFalse(old.is_symlink())
        self.assertEqual(custom.read_text(), "custom")

    def test_index_check_and_corruption(self):
        self.index("--check")
        link = self.tb / "1" / "test.sh"
        link.unlink()
        link.symlink_to("../run.sh")
        self.assertIn("Expected", self.index("--check", success=False).stderr)
        link.unlink()
        link.symlink_to("../entry.sh")
        (self.tb / "99").mkdir()
        self.assertIn("Unexpected numbered entries", self.index("--check", success=False).stderr)

    def test_index_mismatched_and_invalid_numbers(self):
        for value in (1, 0, True, "8"):
            with self.subTest(value=value):
                config = self.tb / "13" / "task.json"
                config.write_text(json.dumps({"number": value}))
                self.assertIn("Invalid or mismatched", self.index("--check", success=False).stderr)


if __name__ == "__main__":
    unittest.main()
