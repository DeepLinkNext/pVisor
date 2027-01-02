"""Offline contracts for the unmodified-input deployment runner."""

import hashlib
import io
import json
import os
import subprocess
import tarfile
import tempfile
import time
import unittest
from pathlib import Path
from unittest.mock import patch

import awesome_probes
import check_awesome
import deploy_awesome as live
import deploy_network_apps as network
import source_matrix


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
        with patch.dict(
            os.environ,
            {
                "PVISOR_DOCKER_HOME": "/foreign",
                "DOCKER_CONFIG": "/host",
                "PVISOR_GUEST_KERNEL": "linux",
            },
        ):
            env = live.environment(self.root)
        self.assertNotIn("DOCKER_CONFIG", env)
        self.assertNotIn("PVISOR_GUEST_KERNEL", env)
        for name in ("HOME", "PVISOR_DOCKER_HOME", "PVISOR_RUN_HOME", "PVISOR_IMAGE_STORE"):
            self.assertTrue(Path(env[name]).is_relative_to(self.root))

    def test_explicit_kernel_reaches_build_and_isolated_worker(self):
        for kernel in ("linux", "rust-native"):
            with self.subTest(kernel=kernel):
                self.trial = live.Trial(
                    self.trial.binary, self.root, self.file, guest_kernel=kernel
                )
                settings = self.run_worker(
                    subprocess.CompletedProcess([], 1, "", ""), "isolated up failed"
                )
                child = live.Trial(self.trial.binary, self.root, self.file, **settings)
                with patch.object(
                    live.subprocess, "run", return_value=subprocess.CompletedProcess([], 0)
                ) as run:
                    for trial, command in [(self.trial, "build"), (child, "up")]:
                        trial.compose(command)
                        self.assertEqual(run.call_args.kwargs["env"]["PVISOR_GUEST_KERNEL"], kernel)

    def test_http_retry_stops_only_after_a_non_restarting_service_exits(self):
        path = self.root / "store/instances/id/session.json"
        path.parent.mkdir(parents=True)
        for state, restart in [
            ("running", "no"),
            ("restarting", "always"),
            ("terminal", "always"),
            ("terminal", "no"),
        ]:
            path.write_text(
                json.dumps(
                    {
                        "state": state,
                        "profile": {
                            "config": {"restart": restart},
                            "compose": {"service": "web"},
                            "exit_code": 1,
                        },
                    }
                )
            )
            with (
                self.subTest(state=state, restart=restart),
                patch.object(
                    awesome_probes,
                    "request",
                    side_effect=[ConnectionRefusedError(), (200, "Hello World!")],
                ),
                patch.object(time, "sleep"),
            ):
                args = ("flask", lambda *_: 80, None, time.monotonic() + 5)
                if state == "terminal" and restart == "no":
                    with self.assertRaisesRegex(RuntimeError, "service web exited with code 1"):
                        awesome_probes.probe(*args, check_services=self.trial.check_services)
                else:
                    self.assertEqual(
                        awesome_probes.probe(*args, check_services=self.trial.check_services),
                        "Flask greeting",
                    )

    def test_private_umask_keeps_samples_private_but_guest_can_traverse_binds(self):
        archive = self.root / "source.tar.gz"
        with tarfile.open(archive, "w:gz") as source:
            entry = tarfile.TarInfo(f"awesome-compose-{live.REVISION}/app/config/settings")
            entry.size = 1
            source.addfile(entry, io.BytesIO(b"x"))
        samples = self.root / "fresh"
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        with patch.object(check_awesome, "ARCHIVE_SHA256", digest):
            previous = os.umask(0o077)
            try:
                live.unpack(archive, samples)
            finally:
                os.umask(previous)
        self.assertEqual(samples.stat().st_mode & 0o777, 0o700)
        self.assertEqual((samples / "app/config").stat().st_mode & 0o777, 0o755)
        self.assertEqual((samples / "app/config/settings").stat().st_mode & 0o777, 0o644)

    def test_memory_override_applies_to_config_and_up_not_build_or_cleanup(self):
        tuned = live.Trial(self.trial.binary, self.root, self.file, 1536)
        with patch.object(
            live.subprocess, "run", return_value=subprocess.CompletedProcess([], 0)
        ) as run:
            for command in ("config", "up", "build", "down"):
                self.trial.compose(command)
                self.assertNotIn("--default-memory", run.call_args.args[0])
                tuned.compose(command)
                argv = run.call_args.args[0]
                if command in {"config", "up"}:
                    self.assertEqual(argv[-3:], ["--default-memory", "1536MiB", command])
                else:
                    self.assertNotIn("--default-memory", argv)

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

    def test_db_first_waits_for_tcp_and_shares_one_startup_deadline(self):
        path = self.root / "spring-postgres/compose.yaml"
        path.parent.mkdir()
        path.touch()
        trial = live.Trial(self.trial.binary, self.root, path, spring_db_first=True)
        with (
            patch.object(trial, "compose") as compose,
            patch.object(trial, "execute", side_effect=["", "ready\n"]) as execute,
            patch.object(time, "monotonic", side_effect=[0, 1, 2, 3]),
            patch.object(time, "sleep"),
        ):
            trial.start_services(10)
        self.assertEqual(trial.result["startup"], "postgres-first")
        self.assertEqual(execute.call_count, 2)
        self.assertIn("-h 127.0.0.1", execute.call_args.args[1])
        first, second = compose.call_args_list
        self.assertEqual(first.args, ("up", "--wait", "--no-build", "--wait-timeout", "10", "db"))
        self.assertEqual(second.args, ("up", "--wait", "--no-build", "--wait-timeout", "7"))
        self.assertEqual(second.kwargs["startup_budget"], 7)

    def test_database_timeout_does_not_start_the_backend(self):
        path = self.root / "spring-postgres/compose.yaml"
        path.parent.mkdir()
        path.touch()
        trial = live.Trial(self.trial.binary, self.root, path, spring_db_first=True)
        with (
            patch.object(trial, "compose") as compose,
            patch.object(time, "monotonic", side_effect=[0, 11]),
            self.assertRaisesRegex(RuntimeError, "startup budget"),
        ):
            trial.start_services(10)
        compose.assert_called_once()
        self.assertEqual(compose.call_args.args[-1], "db")
        for ordinary in (
            live.Trial(self.trial.binary, self.root, path),
            live.Trial(self.trial.binary, self.root, self.file, spring_db_first=True),
        ):
            with patch.object(ordinary, "compose") as compose:
                ordinary.start_services(10)
                compose.assert_called_once()
                self.assertEqual(compose.call_args.args[-1], "10")
                self.assertEqual(ordinary.result["startup"], "compose-up")

    def test_staged_elk_requires_declared_health_on_the_same_instance(self):
        path = self.root / "elasticsearch-logstash-kibana/compose.yaml"
        path.parent.mkdir()
        path.touch()
        trial = live.Trial(
            self.trial.binary, self.root, path, publish_udp=True, elk_search_first=True
        )
        self.assertEqual(trial.result["startup"], "elasticsearch-first")
        table = (
            "NAME\tSERVICE\tSTATUS\tCONTAINER ID\tPORTS\nes\telasticsearch\trunning ({})\t{}\t\n"
        )
        for final_id in ["original", "changed"]:
            with (
                self.subTest(final_id=final_id),
                patch.object(
                    trial,
                    "compose",
                    side_effect=[
                        None,
                        table.format("unhealthy", "original"),
                        table.format("healthy", final_id),
                        None,
                    ],
                ) as compose,
                patch.object(trial, "running", return_value={"original", "log", "kib"}),
                patch.object(time, "sleep"),
            ):
                if final_id == "changed":
                    with self.assertRaisesRegex(RuntimeError, "replaced"):
                        trial.start_services(60)
                    self.assertEqual(compose.call_count, 3)
                else:
                    trial.start_services(60)
                    self.assertEqual(
                        compose.call_args_list[0].args, ("up", "-d", "--no-build", "elasticsearch")
                    )
                    self.assertEqual(compose.call_args.args[:3], ("up", "--wait", "--no-build"))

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
            patch.object(live.subprocess, "run", return_value=worker) as run,
            self.assertRaisesRegex(RuntimeError, error),
        ):
            self.trial.deploy(10, 10)
        self.assertEqual(compose.call_args.args[:2], ("down", "-v"))
        self.assertNotEqual(self.trial.result["outcome"], "pass")
        return json.loads(run.call_args.args[0][-1])

    def test_api_success_does_not_hide_an_orphaned_volume(self):
        (self.root / "store/volumes/orphan").mkdir(parents=True)
        self.run_worker(subprocess.CompletedProcess([], 0, "running\nresponse\n", ""), "residual")
        self.assertEqual(self.trial.result["cleanup"], "fail")

    def test_source_mode_rebuilds_every_local_service_even_with_existing_tags(self):
        services = {
            "web": {"build": {"context": str(self.project)}},
            "api": {"build": {"context": str(self.project)}},
            "db": {"image": "redis"},
        }

        def response(*args, **kwargs):
            if args[0] == "config":
                return {
                    "--format": json.dumps({"services": services}),
                    "--check-runtime": None,
                    "--images": "web:local\napi:local\nredis\n",
                    "--services": "web\napi\ndb\n",
                }[args[1]]
            self.assertIn(args[0], {"build", "down"})

        with (
            patch.object(self.trial, "compose", side_effect=response) as compose,
            patch.object(
                live,
                "catalog",
                return_value={"web:local": "w", "api:local": "a", "redis:latest": "d"},
            ),
            patch.object(
                live.subprocess,
                "run",
                return_value=subprocess.CompletedProcess([], 0, "running\nresponse\n", ""),
            ),
        ):
            self.trial.deploy(10, 20, from_source=True)
        builds = [c.args for c in compose.call_args_list if c.args[0] == "build"]
        self.assertEqual(builds, [("build", "--no-cache", "--timeout", "20", "web", "api")])
        self.assertEqual(self.trial.result["cleanup"], "pass")

    def test_source_mode_rejects_image_only_projects_before_pull(self):
        responses = ['{"services":{"web":{"image":"remote"}}}', None, "remote\n", "web\n"]
        with (
            patch.object(self.trial, "compose", side_effect=responses),
            self.assertRaisesRegex(RuntimeError, "requires a local build"),
        ):
            self.trial.deploy(10, 10, from_source=True)

    def test_source_matrix_has_seven_disjoint_shards_and_no_forbidden_projects(self):
        self.assertEqual(len(source_matrix.WEEK), 7)
        self.assertEqual(len(source_matrix.PROJECTS), 23)
        self.assertEqual(len(set(source_matrix.PROJECTS)), 23)
        self.assertEqual(set(source_matrix.PROJECTS), set(source_matrix.BUILD_SERVICES))
        self.assertEqual(sum(map(len, source_matrix.BUILD_SERVICES.values())), 32)
        self.assertFalse(set(source_matrix.PROJECTS).intersection(live.BLOCKED))
        self.assertTrue(set(source_matrix.PROJECTS).issubset(live.PORTS))

    def test_source_matrix_requires_complete_evidence(self):
        result = dict(
            outcome="pass",
            phase="complete",
            cleanup="pass",
            services=["web"],
            build=["web"],
            check="response",
        )
        report = dict(
            selected=["flask"],
            revision=live.REVISION,
            guest_kernel="rust-native",
            from_source=True,
            counts={"passed": 1},
            projects={"flask": result},
        )
        source_matrix.verify(report, "flask")
        with self.assertRaises(ValueError):
            source_matrix.verify(
                {
                    **report,
                    "selected": ["nginx-nodejs-redis"],
                    "projects": {
                        "nginx-nodejs-redis": {
                            **result,
                            "services": ["web1", "web2"],
                            "build": ["web1"],
                        }
                    },
                },
                "nginx-nodejs-redis",
            )
        for change in [{"build": []}, {"build": ["unknown"]}, {"cleanup": "fail"}, {"check": ""}]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                source_matrix.verify(
                    {**report, "projects": {"flask": {**result, **change}}}, "flask"
                )
        for change in [{"guest_kernel": "linux"}, {"from_source": False}, {"selected": ["other"]}]:
            with self.subTest(change=change), self.assertRaises(ValueError):
                source_matrix.verify({**report, **change}, "flask")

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


class AdaptedNetworkTests(unittest.TestCase):
    def test_wireguard_uses_only_managed_storage_and_nested_guest_init(self):
        server = {
            "image": "linuxserver/wireguard",
            "volumes": ["/lib/modules:/lib/modules:rw", "/usr/src:/usr/src:rw"],
            "environment": {},
            "ports": ["51820:51820/udp"],
            "cap_add": ["NET_ADMIN", "SYS_MODULE"],
        }
        model = {"services": {"wireguard": server}}
        network.adapt("wireguard", model)
        self.assertEqual(server["pid"], "private")
        self.assertEqual(server["cap_add"], ["NET_ADMIN"])
        self.assertEqual(server["volumes"], ["settings:/config"])
        self.assertEqual(server["ports"], ["127.0.0.1:0:51820/udp"])
        self.assertEqual(model["services"]["client"]["volumes"], ["settings:/client:ro"])
        self.assertEqual(server["environment"]["LOG_CONFS"], "false")

    def test_rejects_public_or_fixed_ports_even_after_adaptation(self):
        model = {"services": {"dns": {"ports": ["127.0.0.1:0:53/udp"]}}}
        with tempfile.TemporaryDirectory() as directory:
            network.check_inputs(Path(directory), model)
            for port in ["53:53/udp", "0.0.0.0:0:53/tcp", "127.0.0.1:53:53"]:
                model["services"]["dns"]["ports"] = [port]
                with self.subTest(port=port), self.assertRaises(ValueError):
                    network.check_inputs(Path(directory), model)

    def test_dns_probe_rejects_empty_and_synthetic_answers(self):
        for reply in [b"", b"127.0.0.1\n", b"198.18.0.1\n", b"0.0.0.0\n"]:
            with (
                self.subTest(reply=reply),
                patch.object(subprocess, "check_output", return_value=reply),
                self.assertRaises(RuntimeError),
            ):
                network.dns_answer(12345, "example.org", "udp")
        with patch.object(subprocess, "check_output", return_value=b"1.1.1.1\n") as dig:
            network.dns_answer(12345, "example.org", "tcp")
            self.assertIn("+tcp", dig.call_args.args[0])

    def test_admin_page_and_dns_answers_do_not_replace_doh_or_user_checks(self):
        with (
            patch.object(network, "wait_for"),
            patch.object(network, "dns_answer"),
            patch.object(network, "Trial") as trial,
        ):
            for logs in ["[cloudflare] OK (DoH)", "FTL user: pihole"]:
                trial.compose.return_value = logs
                with self.subTest(logs=logs), self.assertRaises(RuntimeError):
                    network.pihole(trial)
            trial.compose.return_value = "[cloudflare] OK (DoH)\nFTL user: pihole"
            self.assertIn("Cloudflare DoH", network.pihole(trial))


class ProbeTests(unittest.TestCase):
    def test_elk_requires_pipeline_index_and_dashboard(self):
        def ports(service, port):
            if service == "logstash" and port in ("5000/tcp", "5000/udp"):
                return 5000
            return port

        responses = {
            9200: {
                "status": "yellow",
                "hits": {"hits": [{"_source": {"request": "GET /downloads/product_1 HTTP/1.1"}}]},
            },
            9600: {"pipelines": {"main": {"events": {"out": 1}}}},
            5601: {"status": {"overall": {"level": "available"}}},
        }

        def check(port, path, accept, deadline, *, check_services=None):
            if not accept(json.dumps(responses[port])):
                raise RuntimeError("invalid response")

        args = ("elasticsearch-logstash-kibana", ports, None, time.monotonic() + 5)
        with patch.object(awesome_probes, "wait_for", side_effect=check):
            self.assertIn("Kibana", awesome_probes.probe(*args))
            for item, key, invalid in [
                (responses[9600]["pipelines"]["main"], "events", None),
                (responses[9600]["pipelines"]["main"]["events"], "out", 0),
                (responses[9200]["hits"], "hits", []),
                (responses[5601]["status"]["overall"], "level", "unavailable"),
            ]:
                with (
                    patch.dict(item, {key: invalid}),
                    self.assertRaisesRegex(RuntimeError, "invalid response"),
                ):
                    awesome_probes.probe(*args)

    def test_nginx_requires_both_upstreams_then_consecutive_proxy_responses(self):
        ports = {("nginx", 80): 80, ("web1", 5000): 81, ("web2", 5000): 82}
        for last in (3, 4):
            with (
                self.subTest(last=last),
                patch.object(
                    awesome_probes,
                    "request",
                    side_effect=[
                        (200, "web1: Number of visits is: 1"),
                        (502, "not ready"),
                        (200, "web2: Number of visits is: 2"),
                        (200, "web1: Number of visits is: 3"),
                        (200, f"web2: Number of visits is: {last}"),
                    ],
                ) as request,
                patch.object(time, "sleep"),
            ):
                args = ("nginx-nodejs-redis", lambda *key: ports[key], None, time.monotonic() + 5)
                if last == 4:
                    self.assertIn("Redis", awesome_probes.probe(*args))
                else:
                    with self.assertRaisesRegex(RuntimeError, "did not increment"):
                        awesome_probes.probe(*args)
                self.assertEqual([c.args[0] for c in request.call_args_list], [81, 82, 82, 80, 80])

    def test_spring_greeting_alone_does_not_prove_database_initialization(self):
        with (
            patch.object(awesome_probes, "request", return_value=(200, "Hello from Docker!")),
            self.assertRaisesRegex(RuntimeError, "seed rows"),
        ):
            awesome_probes.probe(
                "spring-postgres", lambda *_: 8080, lambda *_: "", time.monotonic() + 5
            )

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
