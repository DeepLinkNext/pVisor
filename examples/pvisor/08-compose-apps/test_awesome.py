"""Offline contracts for the unmodified-input deployment runner."""

import json
import os
import subprocess
import tempfile
import time
import unittest
from pathlib import Path
from unittest.mock import patch

import awesome_probes
import deploy_awesome as live


class DeploymentTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.project = self.root / "samples/flask"
        self.project.mkdir(parents=True)
        self.file = self.project / "compose.yaml"
        self.file.write_text("services: {}")
        (self.root / "logs").mkdir()
        self.trial = live.Trial(self.root / "pvisor", self.root, self.file)

    def test_no_ambient_store_or_host_credentials(self):
        with patch.dict(os.environ, {"PVISOR_DOCKER_HOME": "/foreign", "DOCKER_CONFIG": "/host"}):
            env = live.environment(self.root)
        self.assertNotIn("DOCKER_CONFIG", env)
        for name in ("HOME", "PVISOR_DOCKER_HOME", "PVISOR_RUN_HOME", "PVISOR_IMAGE_STORE"):
            self.assertTrue(Path(env[name]).is_relative_to(self.root))

    def test_inputs_cannot_escape_project_through_a_link(self):
        (self.project / "link").symlink_to(self.root)
        link = self.project / "link"
        for model in (
            {"services": {"web": {"volumes": [f"{link}:/app:ro"]}}},
            {"services": {"web": {"build": {"context": str(link)}}}},
            {"services": {}, "secrets": {"secret": {"file": str(link)}}},
        ):
            with self.subTest(model=model), self.assertRaises(ValueError):
                live.local_inputs(self.project, model)
        live.local_inputs(
            self.project,
            {
                "services": {
                    "web": {"volumes": [f"{self.project}:/app:rw", "/app/deps", "db:/db:rw"]}
                },
                "volumes": {"db": {}},
            },
        )

    def test_blocked_projects_never_invoke_cli(self):
        for project in ("minecraft", "aspnet-mssql", "portainer", "traefik-golang"):
            path = self.root / project / "compose.yaml"
            path.parent.mkdir()
            path.touch()
            trial = live.Trial(self.trial.binary, self.root, path)
            with patch.object(trial, "compose") as compose:
                trial.deploy(10, 10)
                compose.assert_not_called()
            self.assertEqual(trial.result["outcome"], "blocked")

    def test_refuses_host_namespace_and_extra_interfaces_before_launch(self):
        with (
            patch.object(live.os, "readlink", return_value="host"),
            patch.object(live.socket, "if_nameindex") as interfaces,
            patch.object(live.subprocess, "run") as run,
        ):
            interfaces.return_value = [(1, "lo")]
            with self.assertRaises(RuntimeError):
                self.trial.serve("host", 1, 1)
            interfaces.return_value.append((2, "eth0"))
            with self.assertRaises(RuntimeError):
                self.trial.serve("different", 1, 1)
            run.assert_not_called()

    def run_worker(self, worker, error):
        def response(*args, **kwargs):
            if args[0] == "config":
                return {
                    "--format": '{"services":{"web":{"image":"fixture"}}}',
                    "--check-runtime": None,
                    "--images": "fixture\n",
                    "--services": "web\n",
                }[args[1]]
            self.assertIn(args[0], {"logs", "down"})

        with (
            patch.object(self.trial, "compose", side_effect=response) as compose,
            patch.object(live, "catalog", return_value={"fixture:latest": "digest"}),
            patch.object(live.subprocess, "run", return_value=worker),
            self.assertRaisesRegex(RuntimeError, error),
        ):
            self.trial.deploy(10, 10)
        self.assertEqual(compose.call_args.args[:2], ("down", "-v"))
        self.assertNotEqual(self.trial.result["outcome"], "pass")

    def test_api_success_does_not_hide_an_orphaned_volume(self):
        (self.root / "store/volumes/orphan").mkdir(parents=True)
        self.run_worker(subprocess.CompletedProcess([], 0, "running\nresponse\n", ""), "residual")
        self.assertEqual(self.trial.result["cleanup"], "fail")

    def test_failed_worker_still_tears_down_without_copying_logs_to_report(self):
        worker = subprocess.CompletedProcess([], 1, "running\n", "sensitive diagnostic")
        self.run_worker(worker, "isolated probe failed")
        self.assertEqual(self.trial.result["cleanup"], "pass")
        self.assertNotIn("sensitive diagnostic", json.dumps(self.trial.result))

    def test_running_without_a_probe_result_is_never_a_pass(self):
        self.run_worker(
            subprocess.CompletedProcess([], 0, "running\n", ""), "isolated probe failed"
        )

    def test_selected_subset_does_not_shrink_denominator(self):
        outcomes = {
            "flask": {"outcome": "pass"},
            "wireguard": {"outcome": "fail", "phase": "runtime_config"},
            "portainer": {"outcome": "blocked"},
        }
        self.assertEqual(
            live.counts(outcomes, 4, 39),
            {
                "passed": 1,
                "failed": 1,
                "blocked": 1,
                "not_run": 36,
                "selected": 4,
                "corpus": 39,
                "failures_by_phase": {"runtime_config": 1},
            },
        )


class ProbeTests(unittest.TestCase):
    def test_redis_requires_a_second_distinct_result(self):
        for value, status in [(1, 200), (2, 500), (3, 200), (2, 200)]:
            with (
                self.subTest(value=value, status=status),
                patch.object(
                    awesome_probes,
                    "request",
                    side_effect=[
                        (200, "This webpage has been viewed 1 time(s)"),
                        (status, f"This webpage has been viewed {value} time(s)"),
                    ],
                ),
            ):
                args = ("flask-redis", lambda *_: 8000, None, time.monotonic() + 5)
                if value == 2 and status == 200:
                    self.assertIn("Redis", awesome_probes.probe(*args))
                else:
                    with self.assertRaises(RuntimeError):
                        awesome_probes.probe(*args)

    def test_http_200_does_not_accept_mongodb_error_page(self):
        with (
            patch.object(awesome_probes, "request", return_value=(200, "Server not available")),
            patch.object(time, "monotonic", side_effect=[0, 2]),
            patch.object(time, "sleep"),
            self.assertRaisesRegex(RuntimeError, "unexpected content"),
        ):
            awesome_probes.probe("nginx-flask-mongo", lambda *_: 80, None, 1)
