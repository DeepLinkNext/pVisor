"""Host-only tests for command replay integrity and comparison."""

import base64
import tempfile
import unittest
import zlib
from contextlib import redirect_stdout
from io import StringIO
from pathlib import Path

from tests.hardware.agent_replay import dataset, report, runner


class ReplayTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.meta, self.steps = dataset.smoke()

    def fixture(self, change=None):
        for arm in runner.ARMS:
            dest = self.root / arm
            dest.mkdir()
            row = dict(
                backend=arm,
                trace=self.meta["id"],
                commands=self.meta["commands_sha256"],
                complete=True,
                removed=True,
                expected=len(self.steps),
                timeout_s=180,
                image="sample",
                initial=dict(head="base", tree="tree", env="env", wal=arm == "rngk"),
                final=dict(patch=dataset.sha(b"diff"), size=4),
                steps=[],
            )
            for i, step in enumerate(self.steps, 1):
                item = dict(command=step["sha256"], rc=0, timeout=False)
                for stream in ("stdout", "stderr"):
                    (dest / f"{i:03}.{stream}").write_bytes(b"")
                    item[stream] = dict(size=0, sha256=dataset.sha(b""))
                row["steps"].append(item)
            if change:
                change(row)
            (dest / "row.json").write_bytes(dataset.encode(row))

    def compare(self):
        with redirect_stdout(StringIO()):
            return report.compare(self.root, self.meta, self.steps)

    def test_command_lock(self):
        self.steps[0]["command"] += "\n"
        with self.assertRaisesRegex(ValueError, "step 1"):
            dataset.validate(self.steps, len(self.steps), self.meta["commands_sha256"])

    def test_missing_reply_only_reads_receipt(self):
        data = base64.b64encode(zlib.compress(dataset.encode({"token": "abc", "rc": 0})))
        calls = []

        def execute(args, timeout):
            calls.append(args[1])
            if args[1] == runner.GUEST:
                raise RuntimeError("lost reply")
            offset = int(args[-1])
            return str(len(data)).encode() + b":" + data[offset : offset + 20]

        self.assertEqual(runner.receive(execute, {"op": "step", "token": "abc"}), {"rc": 0})
        self.assertEqual(calls.count(runner.GUEST), 1)
        self.assertGreater(calls.count(runner.READ), 1)

    def test_matching_and_damaged_evidence(self):
        self.fixture()
        self.assertTrue(self.compare()["aligned"])
        (self.root / "rngk" / "001.stdout").write_bytes(b"corruption")
        with self.assertRaisesRegex(ValueError, "checksum"):
            self.compare()

    def test_incomplete(self):
        self.fixture(lambda row: row.update(removed=False))
        with self.assertRaisesRegex(ValueError, "incomplete"):
            self.compare()

    def test_matching_failures_are_not_a_passing_smoke_test(self):
        self.fixture(lambda row: row["steps"][1].update(rc=1))
        self.assertFalse(self.compare()["aligned"])

    def test_all_backends_can_differ_from_recording(self):
        self.meta = dict(self.meta, manifest="sha256:fixture")
        for step in self.steps:
            step.update(rc=0, timeout=False)

        def change(row):
            row["image"] = "sample@sha256:fixture"
            row["steps"][1]["rc"] = 128

        self.fixture(change)
        result = self.compare()
        self.assertTrue(result["aligned"])
        for backend in result["backends"].values():
            self.assertEqual(backend["recording_status_differences"], [2])

    def test_first_timeout_and_patch_mismatch(self):
        def change(row):
            row["steps"][2].update(rc=124, timeout=row["backend"] == "rngk")
            if row["backend"] == "linux":
                row["final"]["patch"] = dataset.sha(b"else")

        self.fixture(change)
        result = self.compare()
        self.assertEqual(result["differences"]["status"][0]["step"], 3)
        self.assertFalse(result["patch_same"])

    def test_summary_ignores_time_but_keeps_failure(self):
        a = report.summaries("go test ./...", b"ok  pkg/a 0.43s")
        self.assertEqual(a, ["go ok pkg/a"])
        self.assertEqual(a, report.summaries("go test ./...", b"ok  pkg/a 5s"))
        self.assertNotEqual(a, report.summaries("go test ./...", b"FAIL  pkg/a 0.43s"))
        self.assertEqual(
            report.summaries("pytest", b"=== 2 failed, 4 passed in 5s ==="), ["2 failed 4 passed"]
        )
