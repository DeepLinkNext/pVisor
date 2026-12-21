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
        self.tb = self.root / "tb"
        self.tb.mkdir()
        for name in ("entry.sh", "index.py", "verify.py"):
            shutil.copy2(HERE / name, self.tb / name)
        self.tasks = self.root / "terminal_bench"
        self.tasks.mkdir()
        self.task(1, "regex-log")
        self.task(7, "build-cython-ext", solution=True)
        self.task(10, "git-multibranch")
        self.task(13, "browser-startup")
        self.task(75, "train-fasttext")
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

    def task(self, number, name, solution=False):
        task = self.tasks / name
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
                    f"{self.tasks / expected[0]}/../run.py",
                    str(self.tasks / expected[0]),
                    *expected[1:],
                ],
            )
        return result

    def test_dispatch(self):
        for backend in ("all", "docker", "linux-fw", "rngk"):
            with self.subTest(backend=backend):
                self.dispatch(1, "test.sh", backend, expected=("regex-log", backend))
                self.dispatch(
                    7, "test.sh", backend, expected=("build-cython-ext", backend, "--solution")
                )
                self.dispatch(13, "reproduce.sh", backend, expected=("browser-startup", backend))
        self.dispatch(1, "test.sh", expected=("regex-log", "all"))
        self.dispatch(1, "reproduce.sh", "prepare", expected=("regex-log", "prepare"))
        for backend in ("all", "prepare", "rngk"):
            self.dispatch(
                7,
                "reproduce.sh",
                backend,
                "--all-trajectories",
                expected=("build-cython-ext", backend, "--all-trajectories"),
            )
        self.dispatch(
            7,
            "reproduce.sh",
            "--all-trajectories",
            expected=("build-cython-ext", "all", "--all-trajectories"),
        )
        self.dispatch(
            1,
            "reproduce.sh",
            "--compare-sync-commands",
            expected=("regex-log", "all", "--compare-sync-commands"),
        )
        self.dispatch(
            1,
            "reproduce.sh",
            "all",
            "--compare-sync-commands",
            expected=("regex-log", "all", "--compare-sync-commands"),
        )

    def test_invalid_arguments_do_not_dispatch(self):
        for entry, args in (
            ("test.sh", ("prepare",)),
            ("test.sh", ("--solution",)),
            ("test.sh", ("docker", "extra")),
            ("reproduce.sh", ("other",)),
            ("reproduce.sh", ("docker", "--compare-sync-commands")),
            ("reproduce.sh", ("prepare", "--compare-sync-commands")),
            ("reproduce.sh", ("--unknown",)),
            ("reproduce.sh", ("all", "extra", "extra")),
        ):
            with self.subTest(entry=entry, args=args):
                self.dispatch(1, entry, *args)

    def test_safety_skips(self):
        for number, name in ((10, "git-multibranch"), (75, "train-fasttext")):
            for entry in ("test.sh", "reproduce.sh"):
                for args in ((), ("all",), ("docker",), ("linux-fw",), ("rngk",)):
                    with self.subTest(number=number, entry=entry, args=args):
                        result = self.dispatch(number, entry, *args)
                        self.assertIn("Skipped by safety review", result.stderr)
            self.dispatch(number, "reproduce.sh", "prepare", expected=(name, "prepare"))
            self.dispatch(number, "test.sh", "prepare")

    def test_index_check_and_corruption(self):
        self.index("--check")
        link = self.tb / "1" / "task.json"
        link.unlink()
        link.symlink_to(self.tasks / "build-cython-ext" / "task.json")
        self.assertIn("Expected", self.index("--check", success=False).stderr)
        link.unlink()
        link.symlink_to(self.tasks / "regex-log" / "task.json")
        (self.tb / "99").mkdir()
        self.assertIn("Unexpected numbered entries", self.index("--check", success=False).stderr)

    def test_index_duplicate_and_invalid_numbers(self):
        for value in (1, 0, True, "8"):
            with self.subTest(value=value):
                config = self.tasks / "browser-startup" / "task.json"
                config.write_text(json.dumps({"number": value}))
                self.assertIn("Invalid or duplicate", self.index("--check", success=False).stderr)


if __name__ == "__main__":
    unittest.main()
