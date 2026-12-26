"""Exercise allocation retry decisions without contacting Actions or sleeping."""

import unittest
from unittest.mock import patch

import yaml

from scripts.ci import retry_macos
from tests.fixtures import ROOT


class MacosRetryTests(unittest.TestCase):
    def setUp(self):
        self.run_info = {
            "id": 17,
            "run_attempt": 1,
            "event": "pull_request",
            "path": ".github/workflows/pvisor-benchmark.yml",
            "conclusion": "failure",
            "head_repository": {"id": 31, "owner": {"login": "fork"}},
            "head_branch": "test/foo",
            "head_sha": "abc",
            "pull_requests": [],
        }
        self.job = {
            "id": 23,
            "name": "macOS / macOS Runtime",
            "labels": ["macos-latest"],
            "runner_id": 0,
            "runner_name": "",
            "conclusion": "cancelled",
            "steps": [],
            "check_run_url": "https://api.github.com/repos/a/b/check-runs/99",
        }
        self.pull = {
            "number": 42,
            "state": "open",
            "head": {"sha": "abc", "ref": "test/foo", "repo": {"id": 31}},
        }
        self.jobs = [self.job, {"name": "CI", "conclusion": "failure"}]
        # Hosted runner annotations from run 51831832165, attempt 1.
        self.annotations = [
            {
                "annotation_level": "failure",
                "message": "The job was not acquired by Runner of type hosted even after multiple attempts",
            },
            {
                "annotation_level": "notice",
                "message": "Due to capacity constraints, jobs targeting macOS arm64 runners may experience longer queue times.",
            },
        ]
        self.enterContext(patch.object(retry_macos, "get", side_effect=self.get))
        self.sleep = self.enterContext(patch.object(retry_macos.time, "sleep"))
        self.post = self.enterContext(patch.object(retry_macos.subprocess, "run"))

    def get(self, path):
        if "/jobs?" in path:
            return {"jobs": self.jobs}
        if "/annotations?" in path:
            return self.annotations
        if "/pulls?" in path:
            return [self.pull]
        self.assertEqual(path, "repos/a/b/actions/runs/17")
        return self.run_info

    def test_backoff_and_job_scope(self):
        for attempt, delay in enumerate((60, 180, 300), 1):
            self.run_info["run_attempt"] = attempt
            retry_macos.retry("repos/a/b", self.run_info)
            self.sleep.assert_called_once_with(delay)
            self.post.assert_called_once_with(
                ["gh", "api", "--method", "POST", "repos/a/b/actions/jobs/23/rerun"], check=True
            )
            self.sleep.reset_mock()
            self.post.reset_mock()

    def test_both_unassigned_only_reruns_failed_jobs(self):
        self.jobs.append(dict(self.job, id=24, name="macOS / macOS Core"))
        retry_macos.retry("repos/a/b", self.run_info)
        self.assertEqual(
            self.post.call_args.args[0][-1], "repos/a/b/actions/runs/17/rerun-failed-jobs"
        )

    def test_never_retries_test_failures_or_unconfirmed_cancellations(self):
        for change in (
            {"runner_id": 123},
            {"runner_name": "host"},
            {"steps": [{"name": "checkout"}]},
            {"conclusion": "failure"},
            {"labels": ["ubuntu-latest"]},
            {"name": "other"},
        ):
            self.jobs[0] = dict(self.job, **change)
            retry_macos.retry("repos/a/b", self.run_info)
        self.jobs[0] = self.job
        self.jobs.append({"name": "Benchmark", "conclusion": "failure"})
        retry_macos.retry("repos/a/b", self.run_info)
        self.jobs.pop()
        self.annotations.pop(0)
        retry_macos.retry("repos/a/b", self.run_info)
        self.sleep.assert_not_called()
        self.post.assert_not_called()

    def test_stale_or_cancelled_runs_are_ignored(self):
        for change in (
            {"run_attempt": 4},
            {"conclusion": "cancelled"},
            {"event": "push"},
            {"head_sha": "old"},
            {"pull_requests": [{"number": 43}]},
            {"path": "other.yml"},
        ):
            retry_macos.retry("repos/a/b", dict(self.run_info, **change))
        self.pull["state"] = "closed"
        retry_macos.retry("repos/a/b", self.run_info)
        self.sleep.assert_not_called()
        self.post.assert_not_called()

    def test_push_or_manual_rerun_during_backoff(self):
        for changed, update in (
            (self.pull["head"], {"sha": "new"}),
            (self.run_info, {"run_attempt": 2}),
        ):
            self.sleep.side_effect = lambda _: changed.update(update)
            retry_macos.retry("repos/a/b", self.run_info.copy())
            self.sleep.assert_called_once()
            self.sleep.reset_mock()
            self.pull["head"]["sha"] = "abc"
        self.post.assert_not_called()

    def test_write_job_executes_only_trusted_code(self):
        workflows = ROOT / ".github/workflows"
        workflow = yaml.safe_load((workflows / "retry-macos.yml").read_text())
        pipeline = yaml.safe_load((workflows / "pvisor-benchmark.yml").read_text())
        self.assertEqual(workflow[True]["workflow_run"]["workflows"], [pipeline["name"]])
        caller = pipeline["jobs"]["macos"]["name"]
        macos = yaml.safe_load((workflows / "macos.yml").read_text())
        self.assertEqual(
            retry_macos.MACOS_JOBS,
            {f"{caller} / {job['name']}" for job in macos["jobs"].values()},
        )
        job = workflow["jobs"]["retry"]
        checkout, script = job["steps"]
        self.assertEqual(checkout["with"]["ref"], "${{ github.sha }}")
        self.assertFalse(checkout["with"]["persist-credentials"])
        self.assertEqual(script["run"], "python3 -I scripts/ci/retry_macos.py")
        self.assertEqual({k for k, v in job["permissions"].items() if v == "write"}, {"actions"})
