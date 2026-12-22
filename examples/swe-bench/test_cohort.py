import csv
import unittest

import cohort


def trajectory(commands):
    messages = []
    for i, command in enumerate(commands):
        call = {"function": "bash", "id": str(i), "arguments": {"command": command}}
        messages.append({"role": "assistant", "tool_calls": [call]})
        messages.append({"role": "tool", "tool_call_id": str(i), "content": "Exit code: 0\npytest"})
    messages.pop()
    return {
        "instance_id": "a__b-1",
        "trajectory_format": "mini-swe-agent-1.1",
        "messages": messages,
        "info": {
            "mini_version": "2.1.0",
            "resolved": False,
            "exit_status": "Submitted",
            "config": {
                "environment": {
                    "image": "docker.io/swebench/sweb.eval.x86_64.a_1776_b-1:latest",
                    "cwd": "/testbed",
                    "interpreter": ["bash", "-c"],
                }
            },
        },
    }


SUBMIT = "echo COMPLETE_TASK_AND_SUBMIT_FINAL_OUTPUT && cat /testbed/patch.txt"


class CohortTest(unittest.TestCase):
    def test_batch_and_failed_action(self):
        data = trajectory(["git add a", "grep name a | sort", SUBMIT])
        messages = data["messages"]
        messages[0]["tool_calls"].extend(messages.pop(2)["tool_calls"])
        messages[2]["content"] = "<returncode>1</returncode>"
        row, plan = cohort.classify(data, "test", "abc")
        self.assertEqual(row["tags"], "batch index nonzero pipe search")
        self.assertEqual([a["exit"] for a in plan["actions"]], [0, 1])
        self.assertEqual(plan["submit"]["command"], SUBMIT)

    def test_missing_or_wrong_observation(self):
        data = trajectory(["ls", SUBMIT])
        data["messages"][1]["content"] = "no return code"
        self.assertEqual(cohort.classify(data, "m", "a"), "no_exit_code")
        data["messages"][1]["tool_call_id"] = "other"
        self.assertEqual(cohort.classify(data, "m", "a"), "unpaired")

    def test_length_boundaries(self):
        for n, expected in [(15, "short"), (16, "medium"), (40, "medium"), (41, "long")]:
            row, _ = cohort.classify(trajectory(["ls"] * n + [SUBMIT]), "m", "a")
            self.assertEqual(row["length"], expected)
            self.assertIn("loop", row["tags"])

    def test_sampling(self):
        rows = []
        for instance, command in [("a", "ls"), ("b", "pip -q install x"), ("c", "ls")]:
            row, _ = cohort.classify(trajectory([command, SUBMIT]), "m", instance)
            rows.append(dict(row, instance=instance, resolved=True))
        self.assertEqual(cohort.sample(rows, 1), cohort.sample(rows[::-1], 1))
        self.assertEqual(cohort.sample(rows[1:], 1)[0]["instance"], "c")
        with self.assertRaisesRegex(ValueError, "exhausted"):
            cohort.sample(rows + [dict(rows[0], length="medium", resolved=False)], 2)

    def test_locked_cohort(self):
        with (cohort.HERE / "cohort.csv").open(encoding="utf-8") as stream:
            rows = list(csv.DictReader(stream))
        self.assertEqual(len(rows), 50)
        self.assertEqual(len({r["instance"] for r in rows}), 50)
        self.assertEqual(len({r["repo"] for r in rows}), 12)
        self.assertEqual(len({r["model"] for r in rows}), 10)
        self.assertEqual(sum(r["resolved"] == "True" for r in rows), 25)
        for i, row in enumerate(rows):
            self.assertEqual(row["length"], ("short", "medium", "long")[i % 3])
            self.assertRegex(row["sha256"], r"^[0-9a-f]{64}$")
            self.assertFalse({"download", "loop", "fragment"}.intersection(row["tags"].split()))
