"""Execute the Actions gates against simulated job results, without a runner."""

import json
import os
import subprocess
import sys
import tempfile
import unittest

import yaml

from scripts.ci import ci_scope
from tests.fixtures import ROOT


@unittest.skipUnless(sys.platform == "linux", "Actions gates use Linux bash and jq")
class GateTests(unittest.TestCase):
    def gate(self, workflow, job, plan, passed, outputs):
        path = ROOT / ".github/workflows" / workflow
        gate = yaml.safe_load(path.read_text())["jobs"][job]
        results = {
            name: {
                "result": "success" if name in passed else "skipped",
                "outputs": {"plan": json.dumps(plan)} if name in outputs else {},
            }
            for name in gate["needs"]
        }

        def check(expected):
            proc = subprocess.run(
                ["bash", "-e", "-c", gate["steps"][0]["run"]],
                env={
                    **os.environ,
                    "GITHUB_EVENT_NAME": "pull_request",
                    "RESULTS": json.dumps(results),
                    "PLAN": json.dumps(plan),
                },
                capture_output=True,
                text=True,
                timeout=5,
            )
            self.assertEqual(proc.returncode == 0, expected, proc.stderr or str(results))

        check(True)
        for name in results:
            original = results[name]["result"]
            for invalid in (
                "failure",
                "cancelled",
                "skipped" if original == "success" else "success",
            ):
                with self.subTest(workflow=workflow, job=name, invalid=invalid):
                    results[name]["result"] = invalid
                    check(False)
            results[name]["result"] = original
        if "repository-checks" in results:
            results["fast"]["outputs"]["plan"] = json.dumps({**plan, "core": not plan["core"]})
            check(False)

    def test_fast_checks_validate_the_feature_plan_before_fanout(self):
        workflow = yaml.safe_load((ROOT / ".github/workflows/ci-fast.yml").read_text())
        steps = workflow["jobs"]["fast"]["steps"]
        scope = next(step for step in steps if step.get("id") == "scope")
        plan = ci_scope.execution_plan({"tests/spec/checkpoint/S-001.md"})
        features = plan["features"]["include"]
        for candidate, valid in [
            (plan, True),
            (ci_scope.execution_plan({"README.md"}), True),
            (plan | {"features": {"include": []}}, False),
            (plan | {"features": {"include": features * 2}}, False),
            (plan | {"product": ["linux-product", "feature-cases"]}, False),
            (plan | {"product": ["spec-fixtures", "feature-cases"]}, False),
        ]:
            with self.subTest(plan=candidate), tempfile.NamedTemporaryFile() as output:
                encoded = json.dumps(candidate)
                proc = subprocess.run(
                    ["bash", "-e", "-c", scope["run"]],
                    env={**os.environ, "PLAN": encoded, "GITHUB_OUTPUT": output.name},
                    capture_output=True,
                    text=True,
                    timeout=5,
                )
                self.assertEqual(proc.returncode == 0, valid, proc.stderr)
                self.assertEqual(output.read().decode(), f"plan={encoded}\n" if valid else "")

    def test_full_and_partial_plans_require_exact_success_and_skip_sets(self):
        for paths in [None, {"docs/index.md"}, {"tests/spec/checkpoint/S-001.md"}, {"README.md"}]:
            plan = ci_scope.execution_plan(paths)
            self.gate("ci-preflight.yml", "gate", plan, plan["preflight"], set())
            self.gate("ci-product.yml", "ci", plan, plan["product"], set())
            passed = {"repository-checks", "fast", "preflight"}
            if plan["docs"]:
                passed.add("docs")
            if plan["benchmark"]:
                passed.update(["build", "compare", "vm-guest"])
            if plan["product"]:
                passed.add("product-tests")
            if plan["core"] or plan["runtime"]:
                passed.add("macos")
            self.gate("pvisor-benchmark.yml", "ci", plan, passed, {"repository-checks", "fast"})

    def test_manual_ci_requires_all_branches(self):
        self.gate(
            "ci.yml",
            "ci",
            ci_scope.execution_plan(),
            {"fast", "preflight", "product", "macos"},
            set(),
        )
