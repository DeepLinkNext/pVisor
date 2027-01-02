import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import extract
import run


class ReplayTests(unittest.TestCase):
    def test_inventory(self):
        self.assertNotIn(b"\r", (run.HERE / "catalog.csv").read_bytes())
        total = 0
        for number, row in run.ROWS.items():
            task = run.HERE / "tasks" / str(number)
            config, replay = run.inputs(task)
            self.assertEqual(config["id"], row["id"])
            for script in ("test.sh", "verify.sh"):
                self.assertEqual((task / script).resolve(strict=True), task.parent / "entry.sh")
            ids = [a["id"] for a in replay["actions"]]
            self.assertEqual(len(ids), len(set(ids)))
            total += len(replay["actions"])
        self.assertEqual(len(run.ROWS), 14)
        self.assertEqual(total, 199)

    def test_extracted_plans_match_pinned_replay(self):
        for case in extract.CASES:
            plan = extract.plan_for(case)
            pinned = json.loads((extract.TASKS / str(case["number"]) / "replay.json").read_text())
            self.assertEqual(plan, pinned)

    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.record = Path(temp.name)
        self.config, self.replay = run.inputs(run.HERE / "tasks/1")
        self.events = [dict(id=a["id"], exit=0, sha256="a" * 64) for a in self.replay["actions"]]
        self.events.append(dict(id="git-diff", exit=0, sha256="b" * 64))
        summary = dict(
            selection="all", config=self.config, runs={b: {"exit": 0} for b in run.BACKENDS}
        )
        (self.record / "summary.json").write_text(json.dumps(summary))
        for backend in run.BACKENDS:
            self.write(backend)

    def write(self, backend):
        log = "".join("STEP:" + json.dumps(e) + "\n" for e in self.events)
        (self.record / f"{backend}.log").write_text(log)

    def verify(self, strict=False):
        return run.verify(self.record, self.config, self.replay, strict)

    def test_output_and_exit_divergence(self):
        self.events[1]["sha256"] = "c" * 64
        self.write("linux-fw")
        self.assertTrue(self.verify()["consistent"])
        self.assertFalse(self.verify(strict=True)["consistent"])
        self.events[2]["exit"] = 1
        self.write("linux-fw")
        report = self.verify()
        self.assertFalse(report["consistent"])
        self.assertEqual(report["checks"]["linux-fw"]["first_exit_difference"], 3)

    def test_missing_events_and_patch_mismatch(self):
        self.events[-1]["sha256"] = "0" * 64
        self.write("linux-fw")
        self.assertFalse(self.verify()["consistent"])
        self.events.pop(0)
        self.write("docker")
        with self.assertRaisesRegex(ValueError, "missing"):
            self.verify()

    def test_isolation_and_backend(self):
        with patch("run.subprocess.run") as command:
            command.return_value.returncode = 0
            command.return_value.stdout = ""
            run.run_backend(
                "linux-fw", self.config["image"], self.record, self.record, "pvisor", 60
            )
            args = command.call_args_list[0].args[0]
            self.assertEqual(args[args.index("--network") + 1], "none")
            self.assertEqual(args[args.index("-v") + 1], f"{self.record}:/inputs:ro")
            self.assertEqual(
                command.call_args_list[0].kwargs["env"]["PVISOR_GUEST_KERNEL"], "linux"
            )


if __name__ == "__main__":
    unittest.main()
