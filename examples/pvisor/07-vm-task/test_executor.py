"""Adapter feedback/error contracts, without starting a VM."""

import hashlib
import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import ExitStack
from pathlib import Path
from unittest.mock import patch

from executor import EXAMPLE, ExecutionError, execute, recover_cleanup
from task import run_steps


class ExecutorTests(unittest.TestCase):
    def setUp(self):
        self.stack = ExitStack()
        self.addCleanup(self.stack.close)
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.stack.enter_context(patch.dict(os.environ, {"WORK_ROOT": self.temp.name}))
        self.stack.enter_context(patch("executor.shutil.which", return_value="/bin/pvisor"))
        self.run = self.stack.enter_context(patch("executor.subprocess.run"))
        self.run.return_value.returncode = 0
        self.task = json.loads((EXAMPLE / "task.json").read_text())
        self.task["task_id"] = "framework-assigned-task"
        self.steps = [
            {**step, "exit_code": 0, "stdout": "ok", "stderr": "", "timed_out": False}
            for step in self.task["steps"]
        ]
        self.bundle = {
            "filesystem": {"state": "staged"},
            "review_context": {
                "review_id": "inventory",
                "session_id": "session-1",
                "execution_id": "a-1",
            },
            "run": {
                "state": "completed",
                "exit_code": 0,
                "run_id": "session-1",
                "execution_id": "a-1",
            },
        }
        self.calls = []
        self.override = {}
        self.fail_drop = False
        self.capabilities = {
            "schema_version": 1,
            "operation": "capabilities",
            "run": ["--config", "--stage", "--memory", "--rootfs", "--mount"],
            "inspect": ["--files"],
            "review": ["--json"],
            "drop": ["--reviewed"],
        }
        self.cli = self.stack.enter_context(patch("executor.subprocess.check_output", self.output))

    def output(self, args, **kwargs):
        self.calls.append(args[1])
        if args[1] == "--capabilities":
            return json.dumps(self.capabilities)
        if args[1] == "review":
            self.bundle["run"]["command"] = self.run.call_args.args[0][-3:]
            return json.dumps(self.bundle)
        if args[1] == "inspect":
            self.assertIn("--files", args)
            workspace = kwargs["cwd"]
            return json.dumps(
                {
                    "request_id": self.run.call_args.args[0][-1],
                    "task_sha256": hashlib.sha256(
                        (workspace / "task.json").read_bytes()
                    ).hexdigest(),
                    "steps": self.steps,
                    **self.override,
                }
            )
        if args[1] == "drop":
            self.assertEqual(args[-2:], ["--reviewed", "inventory"])
            if self.fail_drop:
                raise subprocess.CalledProcessError(1, args)
        return ""

    def execute(self):
        return execute(self.task, EXAMPLE / "candidate.patch")

    def test_incompatible_cli_does_not_start_or_create_records(self):
        for command in ["run", "inspect", "review", "drop"]:
            with self.subTest(command=command), patch.dict(self.capabilities, {command: []}):
                with self.assertRaisesRegex(ExecutionError, f"{command} --"):
                    self.execute()
        with patch(
            "executor.subprocess.check_output", side_effect=subprocess.CalledProcessError(2, [])
        ):
            with self.assertRaisesRegex(ExecutionError, "--capabilities"):
                self.execute()
        self.run.assert_not_called()
        self.assertEqual(list(Path(self.temp.name).iterdir()), [])

    def test_caller_input_and_feedback_survive_roundtrip(self):
        feedback = self.execute()
        root = Path(feedback["records_dir"])
        self.assertEqual(json.loads((root / "workspace/task.json").read_text()), self.task)
        self.assertEqual(feedback["task_id"], self.task["task_id"])
        self.assertEqual(feedback["steps"], self.steps)
        self.assertEqual(feedback["session_id"], "session-1")
        self.assertEqual(feedback["requested_image"], self.task["image"])
        for key in ("base_commit", "candidate_patch_sha256"):
            self.assertEqual(feedback[key], self.task[key])
        self.assertNotIn("environment", feedback)
        saved = json.loads((root / "sample.json").read_text())
        status = json.loads((root / "cleanup.json").read_text())
        self.assertNotIn("cleanup_status", saved)
        self.assertEqual({**saved, **status}, feedback)
        self.assertIn("drop", self.calls)
        self.assertEqual(feedback["cleanup_status"], "completed")

    def test_mismatched_review_identity_never_publishes(self):
        for key in ("run_id", "execution_id"):
            with patch.dict(self.bundle["run"], {key: "other"}):
                with self.assertRaisesRegex(ExecutionError, "Review does not match"):
                    self.execute()
        self.assertNotIn("drop", self.calls)
        self.assertEqual(list(Path(self.temp.name).glob("*/sample.json")), [])

    def test_old_review_cannot_authorize_a_retry(self):
        self.execute()
        previous = json.dumps(self.bundle)
        self.calls.clear()
        with patch(
            "executor.subprocess.check_output",
            side_effect=[json.dumps(self.capabilities), previous],
        ):
            with self.assertRaisesRegex(ExecutionError, "Review does not match"):
                self.execute()
        self.assertEqual(len(list(Path(self.temp.name).glob("*/sample.json"))), 1)

    def test_cleanup_failures_return_published_result(self):
        for self.fail_drop in (True, False):
            if not self.fail_drop:
                del self.bundle["review_context"]["review_id"]
            self.calls.clear()
            self.run.reset_mock()
            sample = self.execute()
            self.run.assert_called_once()
            self.assertEqual("drop" in self.calls, self.fail_drop)
            self.assertEqual(sample["cleanup_status"], "failed")
            root = Path(sample["records_dir"])
            saved = json.loads((root / "sample.json").read_text())
            status = json.loads((root / "cleanup.json").read_text())
            self.assertEqual({**saved, **status}, sample)

    def test_recovery_after_interruption_does_not_republish_or_rerun(self):
        original = self.output

        def interrupt(args, **kwargs):
            if args[1] == "drop":
                raise KeyboardInterrupt
            return original(args, **kwargs)

        with (
            patch("executor.subprocess.check_output", interrupt),
            self.assertRaises(KeyboardInterrupt),
        ):
            self.execute()
        (root,) = Path(self.temp.name).iterdir()
        sample = root / "sample.json"
        before = sample.stat()
        self.assertEqual(
            json.loads((root / "cleanup.json").read_text())["cleanup_status"], "pending"
        )
        self.assertEqual(recover_cleanup(root)["cleanup_status"], "completed")
        self.bundle["filesystem"]["state"] = "discarded"
        del self.bundle["review_context"]["review_id"]
        self.assertEqual(recover_cleanup(root)["cleanup_status"], "completed")
        self.assertEqual(self.calls.count("drop"), 1)
        self.assertEqual(before, sample.stat())
        self.run.assert_called_once()

    def test_cleanup_write_failure_can_reconcile_already_discarded_stage(self):
        replace = Path.replace
        events = []

        def full(src, dest):
            events.append(dest.name)
            if events.count("cleanup.json") == 2:
                raise OSError("full")
            return replace(src, dest)

        with patch.object(Path, "replace", full):
            result = self.execute()
        root = Path(result["records_dir"])
        self.assertEqual(events, ["sample.json", "cleanup.json", "cleanup.json"])
        self.assertIn("cleanup_record_error", result)
        self.assertFalse(list(root.glob("*.tmp")))
        self.bundle["filesystem"]["state"] = "discarded"
        self.assertEqual(recover_cleanup(root)["cleanup_status"], "completed")
        self.assertEqual(self.calls.count("drop"), 1)
        self.assertEqual(
            json.loads((root / "cleanup.json").read_text())["cleanup_status"], "completed"
        )

    def test_recovery_rejects_changed_stage_or_execution(self):
        self.fail_drop = True
        root = self.execute()["records_dir"]
        self.fail_drop = False
        self.calls.clear()
        for record, change in (
            ("review_context", {"review_id": "new"}),
            ("run", {"execution_id": "other"}),
            ("filesystem", {"state": "applied"}),
        ):
            with patch.dict(self.bundle[record], change), self.assertRaises(ExecutionError):
                recover_cleanup(root)
        self.assertNotIn("drop", self.calls)
        self.assertEqual(recover_cleanup(root)["cleanup_status"], "completed")
        self.run.assert_called_once()

    def test_recovery_checks_the_complete_sample_and_cleanup_identity(self):
        self.fail_drop = True
        root = Path(self.execute()["records_dir"])
        self.fail_drop = False
        self.calls.clear()
        path = root / "sample.json"
        original = json.loads(path.read_text())
        for key in ("task_id", "requested_image", "base_commit", "candidate_patch_sha256"):
            with self.subTest(key=key), self.assertRaises(ExecutionError):
                path.write_text(json.dumps({**original, key: "other"}))
                recover_cleanup(root)
        for code in (False, 0.0):
            with self.subTest(code=code), self.assertRaises(ExecutionError):
                changed = json.loads(json.dumps(original))
                changed["steps"][0]["exit_code"] = code
                path.write_text(json.dumps(changed))
                recover_cleanup(root)
        path.write_text(json.dumps(original))
        (root / "cleanup.json").write_text('{"request_id":"wrong"}')
        with self.assertRaises(ExecutionError):
            recover_cleanup(root)
        (root / "cleanup.json").unlink()
        (root / "workspace/candidate.patch").write_text("changed")
        with self.assertRaisesRegex(ExecutionError, "patch digest"):
            recover_cleanup(root)
        self.assertNotIn("drop", self.calls)
        self.assertNotIn("review", self.calls)

    def test_bundle_write_failure_is_an_execution_error(self):
        write = Path.write_text

        def fail_bundle(path, text):
            if path.name == "bundle.json":
                raise OSError("full")
            return write(path, text)

        with (
            patch.object(Path, "write_text", fail_bundle),
            self.assertRaisesRegex(ExecutionError, "Cannot save execution record"),
        ):
            self.execute()
        self.assertNotIn("drop", self.calls)

    def test_recovery_never_drops_failed_tools(self):
        self.steps[0]["exit_code"] = 23
        root = self.execute()["records_dir"]
        with self.assertRaisesRegex(ExecutionError, "retain"):
            recover_cleanup(root)
        self.assertNotIn("drop", self.calls)

    def test_unlisted_step_fields_stay_out_of_sample(self):
        self.steps[0]["metadata"] = {"note": "private-canary"}
        sample = self.execute()
        self.assertNotIn("private-canary", json.dumps(sample))
        self.assertIn("private-canary", (Path(sample["records_dir"]) / "feedback.json").read_text())

    def test_previous_attempt_and_changed_seed_cannot_supply_feedback(self):
        first = self.execute()
        for field in ("request_id", "task_sha256"):
            with self.subTest(field=field):
                if field == "task_sha256":
                    self.task["environment"] = {"SEED": "19"}
                self.override = {field: first[field]}
                self.calls.clear()
                with self.assertRaisesRegex(ExecutionError, "this task attempt"):
                    self.execute()
                self.assertNotIn("drop", self.calls)
        self.assertEqual(len(list(Path(self.temp.name).glob("*/sample.json"))), 1)
        self.assertEqual(len(list(Path(self.temp.name).glob("*/feedback.json"))), 3)

    def test_tool_failure_and_timeout_return_observations_without_drop(self):
        for exit_code, timed_out in ((2, False), (None, True)):
            with self.subTest(exit_code=exit_code):
                self.calls.clear()
                self.steps[0].update(exit_code=exit_code, timed_out=timed_out, stderr="feedback")
                feedback = self.execute()
                self.assertEqual(feedback["steps"], self.steps)
                self.assertNotIn("drop", self.calls)

    def test_guest_preparation_failure_is_execution_error(self):
        self.bundle["run"]["exit_code"] = 1
        with self.assertRaises(ExecutionError):
            self.execute()
        self.assertNotIn("inspect", self.calls)
        self.assertNotIn("drop", self.calls)
        self.assertEqual(len(list(Path(self.temp.name).glob("*/bundle.json"))), 1)

    def test_false_is_not_a_successful_execution_code(self):
        self.bundle["run"]["exit_code"] = False
        with self.assertRaises(ExecutionError):
            self.execute()
        self.assertNotIn("inspect", self.calls)
        self.assertNotIn("drop", self.calls)
        self.assertEqual(list(Path(self.temp.name).glob("*/sample.json")), [])

    def test_missing_feedback_is_execution_error(self):
        self.steps = []
        with self.assertRaises(ExecutionError):
            self.execute()
        self.assertNotIn("drop", self.calls)

    def test_invalid_feedback_never_publishes_or_drops(self):
        a, b = self.steps
        cases = {
            "duplicate": [a, a],
            "reversed": [b, a],
            "wrong call": [a, dict(b, tool_call_id="other")],
            "wrong command": [a, dict(b, command="other")],
            "wrong step": [a, dict(b, step=99)],
            "invalid entry": [a, None],
            "non-text stderr": [a, dict(b, stderr=[])],
            "bool exit code": [a, dict(b, exit_code=False)],
            "missing timeout status": [a, dict(b, timed_out=None)],
            "timeout with exit code": [a, dict(b, timed_out=True)],
            "no exit or timeout": [a, dict(b, exit_code=None)],
        }
        for field in ("stdout", "stderr", "exit_code", "timed_out"):
            cases[f"missing {field}"] = [a, {k: v for k, v in b.items() if k != field}]
        for label, steps in cases.items():
            with self.subTest(label=label), tempfile.TemporaryDirectory() as work:
                self.calls.clear()
                self.steps = steps
                with patch.dict(os.environ, WORK_ROOT=work), self.assertRaises(ExecutionError):
                    self.execute()
                self.assertNotIn("drop", self.calls)
                (root,) = Path(work).iterdir()
                self.assertFalse((root / "sample.json").exists())
                self.assertEqual(json.loads((root / "feedback.json").read_text())["steps"], steps)

    def test_publication_failure_retains_feedback_without_drop(self):
        with patch.object(Path, "replace", side_effect=OSError("full")):
            with self.assertRaisesRegex(ExecutionError, "Cannot publish sample"):
                self.execute()
        self.assertNotIn("drop", self.calls)
        (root,) = Path(self.temp.name).iterdir()
        self.assertFalse((root / "sample.json").exists())
        self.assertTrue((root / "feedback.json").is_file())

    def test_startup_failure_without_bundle_is_execution_error(self):
        self.run.return_value.returncode = 1
        with self.assertRaisesRegex(ExecutionError, "exited 1 before creating a stage"):
            self.execute()
        self.assertEqual(self.calls, ["--capabilities"])
        self.assertEqual(len(list(Path(self.temp.name).glob("*/workspace/task.json"))), 1)

    def test_unreadable_record_is_not_reported_as_vm_setup_failure(self):
        def failed_run(args, **kwargs):
            Path(args[args.index("--stage") + 1]).mkdir()
            return subprocess.CompletedProcess(args, 125)

        self.run.side_effect = failed_run
        with patch(
            "executor.subprocess.check_output", side_effect=[json.dumps(self.capabilities), ""]
        ):
            with self.assertRaisesRegex(ExecutionError, "Cannot read execution record.*125"):
                self.execute()


class GuestStepTests(unittest.TestCase):
    @unittest.skipUnless(sys.platform == "linux", "Linux subreaper")
    def test_detached_descendants_reaped_without_touching_unrelated_children(self):
        with (
            tempfile.TemporaryDirectory() as directory,
            subprocess.Popen(["sleep", "10"]) as sibling,
        ):
            try:
                workspace = Path(directory)
                for end in ("exit 0", "exit 23", "sleep 2"):
                    task = {
                        "workdir": directory,
                        "steps": [
                            {
                                "command": "setsid bash -c 'echo $$ > child; sleep 3' & "
                                "while [ ! -s child ]; do sleep .01; done; " + end
                            },
                            {"command": "cat child; rm child"},
                        ],
                    }
                    run_steps(task, workspace, "attempt", "digest", timeout=0.5)
                    first, second = json.loads((workspace / "result.json").read_text())["steps"]
                    self.assertEqual(first["timed_out"], end == "sleep 2")
                    self.assertEqual(second["exit_code"], 0)
                    self.assertNotIn(str(int(second["stdout"])), os.listdir("/proc"))
                    self.assertIsNone(sibling.poll())
            finally:
                sibling.kill()

    def test_exited_shell_cannot_leave_a_writer_for_the_next_step(self):
        for code in (0, 23):
            with self.subTest(code=code), tempfile.TemporaryDirectory() as directory:
                workspace = Path(directory)
                task = {
                    "workdir": directory,
                    "steps": [
                        {
                            "command": "(sleep 0.3; echo stale > metric) </dev/null "
                            f">/dev/null 2>&1 & echo launched; exit {code}"
                        },
                        {"command": "echo current > metric; sleep 0.6; cat metric"},
                    ],
                }
                run_steps(task, workspace, "attempt", "digest", timeout=3)
                first, second = json.loads((workspace / "result.json").read_text())["steps"]
                self.assertFalse(first["timed_out"])
                self.assertEqual(first["exit_code"], code)
                self.assertEqual(first["stdout"], "launched\n")
                self.assertEqual(second["exit_code"], 0)
                self.assertEqual(second["stdout"], "current\n")

    def test_timed_out_background_job_cannot_overwrite_next_step(self):
        with tempfile.TemporaryDirectory() as directory:
            workspace = Path(directory)
            task = {
                "workdir": directory,
                "steps": [
                    {"command": "(sleep 0.6; echo stale > metric) & wait", "metadata": "private"},
                    {"command": "echo current > metric"},
                ],
            }
            run_steps(task, workspace, "attempt", "digest", timeout=0.25)
            steps = json.loads((workspace / "result.json").read_text())["steps"]
            self.assertTrue(steps[0]["timed_out"])
            self.assertNotIn("metadata", steps[0])
            self.assertEqual(steps[1]["exit_code"], 0)
            subprocess.run(["sleep", "0.7"], check=True, timeout=3)
            self.assertEqual((workspace / "metric").read_text(), "current\n")

    def test_invalid_utf8_does_not_interrupt_batch(self):
        with tempfile.TemporaryDirectory() as directory:
            workspace = Path(directory)
            commands = ["echo first", r"printf '\377'; printf '\376' >&2; exit 23", "echo last"]
            task = {"workdir": directory, "steps": [{"command": cmd} for cmd in commands]}
            run_steps(task, workspace, "attempt", "digest")
            result = json.loads((workspace / "result.json").read_text())
            self.assertEqual(result["request_id"], "attempt")
            self.assertEqual(result["task_sha256"], "digest")
            steps = result["steps"]
            self.assertEqual([step["exit_code"] for step in steps], [0, 23, 0])
            self.assertEqual(steps[1]["stdout"], "\ufffd")
            self.assertEqual(steps[1]["stderr"], "\ufffd")
            self.assertEqual(steps[2]["stdout"], "last\n")


if __name__ == "__main__":
    unittest.main()
