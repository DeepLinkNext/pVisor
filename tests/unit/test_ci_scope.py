"""Regression checks for selective PR verification."""

import unittest
from unittest.mock import patch

from scripts.ci import ci_scope


class ScopeTests(unittest.TestCase):
    def test_known_inputs_and_conservative_default(self):
        for path, groups in {
            "docs/src/en/index.md": set(),
            "tests/unit/test_ci_scope.py": set(),
            "plugins/test/hosts/package-lock.json": {"core"},
            "apps/cli/tests/export_cli.rs": {"runtime"},
            "crates/pvisor/tests/store.rs": {"runtime"},
            "crates/pvisor-core/tests/contract.rs": {"core"},
            "tests/spec/docker-cli/regression/docker_cli.rs": {"core", "runtime"},
            "benchmark/criterion/src/main.rs": {"benchmark"},
            "scripts/ci/vm_guest_gate.py": {"benchmark"},
            ".github/workflows/macos.yml": {"core", "runtime"},
            ".github/workflows/pvisor-benchmark.yml": {"benchmark"},
            "apps/cli/src/main.rs": set(ci_scope.JOBS),
            "crates/pvisor/src/image/cache/http.rs": set(ci_scope.JOBS),
            "Cargo.lock": set(ci_scope.JOBS),
            "fw/Makefile": set(ci_scope.JOBS),
            "pvisor-kernel/build.py": set(ci_scope.JOBS),
            "new-package/build.rs": set(ci_scope.JOBS),
        }.items():
            with self.subTest(path=path):
                self.assertEqual(ci_scope.affected(path), groups)

    def setUp(self):
        self.event = {
            "repository": {"full_name": "a/b"},
            "pull_request": {
                "number": 303,
                "base": {"sha": "base"},
                "head": {"repo": {"id": 42}, "ref": "topic", "sha": "head"},
            },
        }
        self.run = {
            "id": 8,
            "head_sha": "old",
            "head_repository": {"id": 42},
            "referenced_workflows": [{"ref": "refs/pull/303/merge", "sha": "merge"}],
            "html_url": "previous",
        }
        self.jobs = [
            {"name": name, "conclusion": "success"}
            for names in ci_scope.JOBS.values()
            for name in names
        ]
        self.jobs.append(
            {
                "name": "Repository cleanliness",
                "conclusion": "success",
                "steps": [{"name": "Select checks / base base", "conclusion": "success"}],
            }
        )
        self.changes = self.enterContext(patch.object(ci_scope, "changes"))
        self.enterContext(
            patch.object(ci_scope.subprocess, "check_output", return_value="merged\n")
        )
        self.commit = {"parents": [{"sha": "merged"}, {"sha": "old"}]}
        self.changes.side_effect = [set(ci_scope.JOBS), set()]
        self.ancestor = self.enterContext(patch.object(ci_scope.subprocess, "run"))
        self.ancestor.return_value.returncode = 0
        self.api = self.enterContext(patch.object(ci_scope, "api"))
        self.api.side_effect = [
            {"workflow_runs": [self.run]},
            self.commit,
            {"jobs": self.jobs, "total_count": len(self.jobs)},
        ]

    def test_docs_only_needs_no_history(self):
        self.changes.side_effect = [set()]
        self.assertEqual(ci_scope.plan(self.event, 9), ({}, set()))
        self.api.assert_not_called()

    @patch.dict("os.environ", GITHUB_SERVER_URL="https://github.com")
    def test_full_rerun_keeps_completed_groups_and_retries_unassigned_runtime(self):
        self.api.side_effect = [
            {"workflow_runs": [self.run]},
            {"jobs": self.jobs, "total_count": len(self.jobs)},
        ]
        for job in self.jobs:
            if job["name"] in ci_scope.JOBS["runtime"]:
                job["conclusion"] = "cancelled"
        reused, needed = ci_scope.plan(self.event, 9, attempt=2)
        self.assertEqual(needed - reused.keys(), {"runtime"})
        self.assertEqual(reused["benchmark"], "https://github.com/a/b/actions/runs/9/attempts/1")
        self.assertEqual(self.api.call_count, 2)

    def test_incomplete_benchmark_evidence_cannot_pass(self):
        self.jobs.pop(0)
        self.api.side_effect = [
            {"workflow_runs": [self.run]},
            self.commit,
            {"jobs": self.jobs, "total_count": len(self.jobs)},
        ]
        reused, _ = ci_scope.plan(self.event, 9)
        self.assertNotIn("benchmark", reused)

    def test_only_failed_group_runs_on_unrelated_followup(self):
        for job in self.jobs:
            if job["name"] in ci_scope.JOBS["runtime"]:
                job["conclusion"] = "cancelled"
        reused, needed = ci_scope.plan(self.event, 9)
        self.assertEqual(needed - reused.keys(), {"runtime"})
        self.assertEqual(reused, {"benchmark": "previous", "core": "previous"})

    def test_runtime_test_edit_reuses_only_unaffected_groups(self):
        self.changes.side_effect = [set(ci_scope.JOBS), {"runtime"}]
        reused, _ = ci_scope.plan(self.event, 9)
        self.assertEqual(set(reused), {"core", "benchmark"})

    def test_partial_or_failed_benchmark_never_reuses_older_pass(self):
        self.jobs[0]["conclusion"] = "failure"
        self.api.side_effect = [
            {"workflow_runs": [self.run, dict(self.run, id=7)]},
            self.commit,
            {"jobs": self.jobs, "total_count": len(self.jobs)},
        ]
        reused, _ = ci_scope.plan(self.event, 9)
        self.assertNotIn("benchmark", reused)
        self.assertEqual(self.api.call_count, 3)

    def test_same_reported_baseline_but_changed_merge_parent_requires_fresh_run(self):
        self.commit["parents"][0]["sha"] = "other"
        self.assertEqual(ci_scope.plan(self.event, 9)[0], {})

    def test_changed_benchmark_baseline_requires_fresh_run(self):
        self.jobs[-1]["steps"][0]["name"] = "Select checks / base other"
        self.assertEqual(ci_scope.plan(self.event, 9)[0], {})

    def test_another_fork_or_current_run_never_supplies_results(self):
        self.api.side_effect = [
            {
                "workflow_runs": [
                    dict(self.run, head_repository={"id": 99}),
                    dict(self.run, id=9),
                ]
            }
        ]
        self.assertEqual(ci_scope.plan(self.event, 9)[0], {})
        self.ancestor.assert_not_called()

    def test_disconnected_history_runs_again(self):
        self.ancestor.return_value.returncode = 1
        self.assertEqual(ci_scope.plan(self.event, 9)[0], {})

    def test_critical_change_requires_all_groups(self):
        self.changes.side_effect = [set(ci_scope.JOBS), set(ci_scope.JOBS)]
        self.assertEqual(ci_scope.plan(self.event, 9), ({}, set(ci_scope.JOBS)))
        self.assertEqual(self.api.call_count, 1)
