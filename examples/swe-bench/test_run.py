import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import run


class ReplayTests(unittest.TestCase):
    def test_inventory(self):
        total = 0
        for number, row in run.ROWS.items():
            task = run.HERE / "tasks" / str(number)
            config, replay = run.inputs(task)
            self.assertEqual(config["instance"], row["instance"])
            for script in ("test.sh", "verify.sh"):
                self.assertEqual((task / script).resolve(strict=True), task.parent / "entry.sh")
            calls = replay["actions"] + [replay["submit"]]
            self.assertEqual(len({a["id"] for a in calls}), len(calls))
            self.assertEqual(sum(a["exit"] != 0 for a in replay["actions"]), int(row["nonzero"]))
            total += len(replay["actions"])
        self.assertEqual(total, 1632)

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.record = Path(temp.name)
        self.config, self.replay = run.inputs(run.HERE / "tasks/1")
        self.events = [
            dict(id=a["id"], exit=a["exit"], sha256="a" * 64) for a in self.replay["actions"]
        ]
        self.events.extend(
            [
                dict(id=key, exit=0, sha256="b" * 64)
                for key in (self.replay["submit"]["id"], "git-diff")
            ]
        )
        summary = dict(
            selection="all", config=self.config, runs={b: {"exit": 0} for b in run.BACKENDS}
        )
        (self.record / "summary.json").write_text(json.dumps(summary))
        for backend in run.BACKENDS:
            self.write(backend)

    def write(self, backend):
        log = "".join("SWE:" + json.dumps(e) + "\n" for e in self.events)
        (self.record / f"{backend}.log").write_text(log)

    def verify(self, strict=False):
        return run.verify(self.record, self.config, self.replay, strict)

    def test_output_and_exit_divergence(self):
        self.events[1]["sha256"] = "c" * 64
        self.write("linux-fw")
        self.assertTrue(self.verify()["consistent"])
        self.assertFalse(self.verify(strict=True)["consistent"])
        self.events[6]["exit"] = 0
        self.write("rngk")
        report = self.verify()
        self.assertFalse(report["consistent"])
        self.assertEqual(report["checks"]["rngk"]["first_exit_difference"], 7)

    def test_missing_events_and_patch_mismatch(self):
        self.events[-1]["sha256"] = "0" * 64
        self.write("rngk")
        self.assertFalse(self.verify()["consistent"])
        self.events.pop(0)
        self.write("docker")
        with self.assertRaisesRegex(ValueError, "missing"):
            self.verify()

    def test_isolation_and_backend(self):
        with patch("run.subprocess.run") as command:
            command.return_value.returncode = 0
            run.run_backend("rngk", self.config["image"], self.record, self.record, "pvisor", 60)
            args = command.call_args.args[0]
            self.assertEqual(args[args.index("--network") + 1], "none")
            self.assertEqual(args[args.index("-v") + 1], f"{self.record}:/inputs:ro")
            self.assertEqual(command.call_args.kwargs["env"]["PVISOR_GUEST_KERNEL"], "rust-native")
            self.assertIn(self.config["image"], args)
