"""Regression checks for selective PR verification."""

import json
import unittest
from pathlib import Path
from unittest.mock import patch

import yaml

from scripts.ci import ci_scope
from tests.fixtures import ROOT


class ScopeTests(unittest.TestCase):
    def test_known_inputs_and_conservative_default(self):
        for path, groups in {
            "docs/src/en/index.md": set(),
            "tests/unit/test_ci_scope.py": set(),
            "plugins/test/hosts/package-lock.json": {"core"},
            "apps/cli/tests/export_cli.rs": {"runtime", "windows"},
            "apps/agent/tests/command.rs": {"core", "windows"},
            "apps/replay/tests/managed_replay.rs": {"core", "windows"},
            "crates/pvisor/tests/store.rs": {"runtime", "windows"},
            "crates/pvisor-core/tests/contract.rs": {"core", "windows"},
            "tests/spec/docker-cli/regression/docker_cli.rs": {"core", "runtime", "windows"},
            "benchmark/criterion/src/main.rs": {"benchmark"},
            "scripts/ci/vm_guest_gate.py": {"benchmark"},
            ".github/workflows/macos.yml": {"core", "runtime"},
            ".github/workflows/pvisor-benchmark.yml": set(ci_scope.JOBS),
            "apps/cli/src/main.rs": set(ci_scope.JOBS),
            "crates/pvisor/src/image/cache/http.rs": set(ci_scope.JOBS),
            "Cargo.lock": set(ci_scope.JOBS),
            "guest/pvisor-init/tests/api_contract.rs": {"core", "windows"},
            "guest/firmware/Makefile": set(ci_scope.JOBS),
            "guest/kernel/build.py": set(ci_scope.JOBS),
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
        self.assertEqual(
            reused, {"benchmark": "previous", "core": "previous", "windows": "previous"}
        )

    def test_runtime_test_edit_reuses_only_unaffected_groups(self):
        self.changes.side_effect = [set(ci_scope.JOBS), {"runtime"}]
        reused, _ = ci_scope.plan(self.event, 9)
        self.assertEqual(set(reused), {"core", "benchmark", "windows"})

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


def package(name, *deps):
    return {
        "name": name,
        "manifest_path": str(Path.cwd() / "crates" / name / "Cargo.toml"),
        "dependencies": [{"name": d, "rename": "alias", "optional": True} for d in deps],
    }


class ExecutionPlanTests(unittest.TestCase):
    @patch.object(ci_scope, "api")
    def test_baseline_requires_the_exact_trusted_push_and_unchanged_toolchain(self, api):
        event = {
            "repository": {"id": 42, "full_name": "a/b"},
            "pull_request": {"base": {"ref": "main", "sha": "base"}},
        }
        run = {
            "id": 7,
            "event": "push",
            "head_branch": "main",
            "head_sha": "base",
            "head_repository": {"id": 42},
            "conclusion": "success",
        }
        api.return_value = {"workflow_runs": [run]}
        for path in ("mise.lock", "tasks/build.toml", "tasks/benchmark.toml"):
            self.assertIsNone(ci_scope.baseline_run(event, {path}))
        api.assert_not_called()
        self.assertEqual(ci_scope.baseline_run(event, {"crates/pvisor/src/lib.rs"}), 7)
        for change in [
            {"head_sha": "other"},
            {"head_repository": {"id": 1}},
            {"head_branch": "topic"},
            {"conclusion": "failure"},
            {"event": "pull_request"},
        ]:
            api.return_value = {"workflow_runs": [run | change]}
            self.assertIsNone(ci_scope.baseline_run(event, set()))

    def test_lightweight_changes_allocate_no_product_jobs(self):
        for path in ["docs/src/index.md", "README.md", "tests/unit/test_ci_scope.py"]:
            with self.subTest(path=path):
                plan = ci_scope.execution_plan({path})
                self.assertEqual(plan["product"], [])
                self.assertFalse(plan["benchmark"] or plan["core"] or plan["runtime"])
                self.assertNotIn("checks", plan["preflight"])
        self.assertTrue(ci_scope.execution_plan({"docs/src/index.md"})["docs"])
        self.assertIn(
            "python", ci_scope.execution_plan({"tests/unit/test_ci_scope.py"})["preflight"]
        )

    def test_case_only_and_removed_owner(self):
        plan = ci_scope.execution_plan({"tests/spec/checkpoint/S-001.md"})
        self.assertEqual(
            plan["product"],
            ["feature-cases", "linux-firmware", "linux-kernel", "linux-product", "spec-fixtures"],
        )
        self.assertEqual([r["feature"] for r in plan["features"]["include"]], ["checkpoint"])
        self.assertEqual(plan["preflight"], [])
        for paths in [
            {"tests/spec/deleted/S-001.md"},
            {"tests/spec/checkpoint/S-001.md", "Cargo.lock"},
        ]:
            self.assertEqual(
                ci_scope.execution_plan(paths)["features"], ci_scope.execution_plan()["features"]
            )

    def test_unknown_inputs_and_shared_fixtures_are_conservative(self):
        full = ci_scope.execution_plan()
        for path in ["Cargo.lock", "new-tree/run", "mise.toml", "scripts/ci/ci_scope.py"]:
            self.assertEqual(ci_scope.execution_plan({path}), full)
        self.assertEqual(ci_scope.execution_plan({"tests/fixtures.py"})["product"], full["product"])

    def test_workspace_reverse_dependencies_include_optional_and_renamed_consumers(self):
        packages = [
            package("base"),
            package("client", "base"),
            package("app", "client"),
            package("other"),
        ]
        self.assertEqual(
            ci_scope.consumers({"crates/base/src/lib.rs"}, packages), {"base", "client", "app"}
        )

    def test_rust_test_packages_match_default_linux_workflow(self):
        jobs = yaml.safe_load((ROOT / ".github/workflows/ci-product.yml").read_text())["jobs"]
        commands = [step.get("run", "") for step in jobs["rust-test"]["steps"]]
        prefix = "mise run test-rust -- "
        runs = [cmd.removeprefix(prefix).split() for cmd in commands if cmd.startswith(prefix)]
        self.assertEqual(len(runs), 1)
        self.assertCountEqual(runs[0], ci_scope.RUST_TEST_PACKAGES)

    @patch.object(ci_scope.subprocess, "check_output")
    def test_each_runtime_package_keeps_default_tests_without_a_dev_edge(self, metadata):
        owners = ("pvisor", "pvisor-vm")
        metadata.return_value = json.dumps({"packages": [package(name) for name in owners]})
        for name in owners:
            with self.subTest(package=name):
                plan = ci_scope.execution_plan({f"crates/{name}/src/lib.rs"})
                self.assertEqual(plan["packages"], [name])
                self.assertIn("rust-test", plan["product"])
                self.assertIn("gateway-features", plan["product"])

    @patch.object(ci_scope.subprocess, "check_output", side_effect=OSError)
    def test_metadata_unavailable_keeps_full_plan(self, _):
        self.assertEqual(
            ci_scope.execution_plan({"apps/cli/src/main.rs"}), ci_scope.execution_plan()
        )

    @patch.object(ci_scope.subprocess, "check_output", return_value=b'{"packages":[]}')
    @patch.object(ci_scope, "consumers", return_value={"pvisor-cli"})
    def test_mixed_diff_never_subtracts_another_paths_checks(self, _consumers, _metadata):
        cli = {"apps/cli/src/main.rs"}
        plan = ci_scope.execution_plan(cli)
        self.assertIn("cli-test", plan["product"])
        self.assertIn("gateway-features", plan["product"])
        self.assertNotIn("rust-test", plan["product"])
        paths = cli | {"docs/index.md"}
        plan = ci_scope.execution_plan(paths)
        self.assertTrue(plan["docs"])
        self.assertEqual(plan["packages"], ["pvisor-cli"])
        self.assertNotIn("rust-gateway", plan["preflight"])
        mixed = ci_scope.execution_plan(paths | {"crates/pvisor/tests/store.rs"})
        self.assertIn("rust-test", mixed["product"])
        self.assertEqual(mixed["packages"], [])
        mixed = ci_scope.execution_plan(paths | {"crates/pvisor-gateway/tests/headers.rs"})
        self.assertIn("rust-gateway", mixed["preflight"])
        self.assertEqual(mixed["packages"], [])
        self.assertEqual(ci_scope.execution_plan(paths | {"Cargo.lock"}), ci_scope.execution_plan())

    def test_reuse_is_independent_of_prerequisite_expansion(self):
        plan = ci_scope.execution_plan(
            {"apps/cli/tests/new.rs"}, {"windows": "prior", "runtime": "prior"}
        )
        self.assertNotIn("windows", plan["product"])
        self.assertFalse(plan["runtime"])
        self.assertIn("linux-product", plan["product"])
        self.assertIn("cli-test", plan["product"])
