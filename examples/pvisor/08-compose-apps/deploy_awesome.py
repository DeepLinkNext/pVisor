"""Deploy pinned upstream Compose projects in private Linux network namespaces."""

import argparse
import hashlib
import json
import os
import socket
import subprocess
import sys
import tempfile
import time
from collections import Counter
from pathlib import Path

from awesome_probes import PORTS, probe
from check_awesome import REVISION, unpack

HERE = Path(__file__).resolve().parent

BLOCKED = {
    "aspnet-mssql": "SQL Server licence acceptance required",
    "minecraft": "Minecraft EULA acceptance required",
    "portainer": "requires host Docker socket",
    "traefik-golang": "requires host Docker socket",
}


def environment(root, guest_kernel=None):
    env = {
        "PATH": "/usr/bin:/bin",
        "HOME": str(root / "home"),
        "DOCKER_HOST": f"unix://{root}/disabled.sock",
        "PVISOR_DOCKER_HOME": str(root / "store"),
        "PVISOR_IMAGE_STORE": str(root / "images"),
        "PVISOR_RUN_HOME": str(root / "runs"),
    }
    if guest_kernel is not None:
        env["PVISOR_GUEST_KERNEL"] = guest_kernel
    return env


def local_inputs(directory, model):
    """Never share host resources outside this project's disposable copy."""
    for service in model["services"].values():
        build = service.get("build")
        if build:
            context = Path(build["context"])
            definition = context / build.get("dockerfile", "Dockerfile")
            if not context.resolve().is_relative_to(
                directory
            ) or not definition.resolve().is_relative_to(directory):
                raise ValueError("external build input")
        for mount in service.get("volumes", []):
            if not isinstance(mount, str):
                raise ValueError("unrecognised mount")
            if ":" in mount:
                source, _, _ = mount.rsplit(":", 2)
                if source not in model.get("volumes", {}):
                    path = Path(source).resolve(strict=True)
                    if not path.is_relative_to(directory) or not (path.is_file() or path.is_dir()):
                        raise ValueError("external or special bind source")
    for secret in model.get("secrets", {}).values():
        path = Path(secret["file"]).resolve(strict=True)
        if not path.is_relative_to(directory) or not path.is_file():
            raise ValueError("external secret source")


def catalog(root):
    file = root / "store/images.json"
    if not file.exists():
        return {}
    return {image["reference"]: image["digest"] for image in json.loads(file.read_bytes())}


def cleaned(root):
    store = root / "store"
    networks = store / "networks.json"
    return (
        not any((store / "instances").glob("*/session.json"))
        and not any((store / "volumes").glob("*"))
        and (
            not networks.exists()
            or all(n["builtin"] for n in json.loads(networks.read_bytes())["networks"])
        )
    )


class Trial:
    def __init__(
        self,
        binary,
        root,
        file,
        default_memory_mib=None,
        spring_db_first=False,
        publish_udp=False,
        elk_search_first=False,
        guest_caps=(),
        guest_kernel=None,
    ):
        self.binary = binary
        self.root = root
        self.file = file
        self.default_memory_mib = default_memory_mib
        self.publish_udp = publish_udp
        self.guest_caps = guest_caps
        self.guest_kernel = guest_kernel
        self.name = file.parent.name
        self.db_first = spring_db_first and self.name == "spring-postgres"
        self.search_first = elk_search_first and self.name == "elasticsearch-logstash-kibana"
        self.project = "live-" + self.name.lower()
        self.log = root / "logs" / (self.name + ".log")
        self.result = {
            "project": self.name,
            "compose_sha256": hashlib.sha256(file.read_bytes()).hexdigest(),
            "outcome": "not_run",
            "cleanup": "not_needed",
            "startup": "compose-up",
        }
        if self.db_first:
            self.result["startup"] = "postgres-first"
        if self.search_first:
            self.result["startup"] = "elasticsearch-first"

    def compose(self, *args, timeout=120, capture=False, startup_budget=None):
        command = [self.binary, "compose", "-p", self.project, "-f", self.file]
        if self.publish_udp:
            command.append("--publish-udp")
        for cap in self.guest_caps:
            command.extend(["--allow-guest-cap", cap])
        if self.default_memory_mib is not None and args[0] in {"config", "up"}:
            command.extend(["--default-memory", f"{self.default_memory_mib}MiB"])
        command.extend(args)
        env = environment(self.root, self.guest_kernel)
        if startup_budget is not None:
            # --wait-timeout covers dependencies and health, not the initial VM boot.
            env["PVISOR_OCI_START_DEADLINE_NS"] = str(
                time.clock_gettime_ns(time.CLOCK_MONOTONIC) + startup_budget * 10**9
            )
        with self.log.open("ab") as log:
            log.write(f"\ncompose {args[0]}\n".encode())
            log.flush()
            result = subprocess.run(
                command,
                cwd=self.file.parent,
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE if capture else log,
                stderr=subprocess.STDOUT if capture and args[0] == "logs" else log,
                timeout=timeout,
            )
        if result.returncode:
            raise RuntimeError(f"compose {args[0]} exited {result.returncode}")
        if capture:
            return result.stdout.decode()

    def port(self, service, guest):
        endpoint = self.compose("port", service, str(guest), capture=True, timeout=10).strip()
        host, number = endpoint.rsplit(":", 1)
        if host not in {"127.0.0.1", "0.0.0.0"} or not 0 < int(number) <= 65535:
            raise RuntimeError("unexpected port binding")
        return int(number)

    def execute(self, service, script, user=None, *, timeout=300):
        args = ["-u", user] if user else []
        return self.compose(
            "exec",
            "-T",
            "--interactive=false",
            *args,
            service,
            "sh",
            "-ec",
            script,
            timeout=timeout,
            capture=True,
        )

    def running(self):
        return set(self.compose("ps", "-q", capture=True, timeout=15).splitlines())

    def check_services(self):
        # A stopped service with no restart policy cannot recover during a probe.
        for path in (self.root / "store/instances").glob("*/session.json"):
            session = json.loads(path.read_bytes())
            profile = session["profile"]
            if session["state"] == "terminal" and profile["config"]["restart"] == "no":
                raise RuntimeError(
                    f"service {profile['compose']['service']} exited with code {profile['exit_code']}"
                )

    def start_services(self, budget):
        deadline = time.monotonic() + budget

        def remaining():
            seconds = deadline - time.monotonic()
            if seconds <= 0:
                raise RuntimeError("startup budget exhausted")
            return max(1, int(seconds))

        def up(seconds, *services):
            self.compose(
                "up",
                "--wait",
                "--no-build",
                "--wait-timeout",
                str(seconds),
                *services,
                timeout=seconds + 45,
                startup_budget=seconds,
            )

        if self.search_first:
            self.compose(
                "up",
                "-d",
                "--no-build",
                "elasticsearch",
                timeout=budget + 45,
                startup_budget=budget,
            )
            # Keep the declared health check. Only this explicit staged run
            # permits its initial unhealthy state to recover on the same VM.
            search_id = None
            while True:
                table = self.compose("ps", "elasticsearch", capture=True, timeout=remaining())
                rows = [line.split("\t") for line in table.splitlines()[1:]]
                if len(rows) != 1 or len(rows[0]) < 4 or rows[0][1] != "elasticsearch":
                    raise RuntimeError("Elasticsearch stopped during startup")
                status, current = rows[0][2:4]
                if search_id is not None and current != search_id:
                    raise RuntimeError("Elasticsearch replaced during startup")
                search_id = current
                if status == "running (healthy)":
                    break
                time.sleep(1)
            up(remaining())
            if search_id not in self.running():
                raise RuntimeError("Elasticsearch replaced during project start")
            return
        if not self.db_first:
            up(budget)
            return
        up(budget, "db")
        # PostgreSQL also starts a temporary, socket-only server during initdb.
        while True:
            ready = self.execute(
                "db",
                'if pg_isready -q -h 127.0.0.1 -U "${POSTGRES_USER:-postgres}" '
                '-d "$POSTGRES_DB"; then echo ready; fi',
                timeout=remaining(),
            )
            if ready.strip() == "ready":
                break
            time.sleep(1)
        up(remaining())

    def serve(self, previous, expected, budget):
        # Wildcard bindings (including databases) must never appear on a host interface.
        if previous == os.readlink("/proc/self/ns/net") or socket.if_nameindex() != [(1, "lo")]:
            raise RuntimeError("expected a new loopback-only network namespace")
        subprocess.run(["ip", "link", "set", "lo", "up"], check=True, timeout=5)
        self.start_services(budget)
        before = self.running()
        if len(before) != expected:
            raise RuntimeError("not all services are running")
        print("running", flush=True)
        assertion = probe(
            self.name,
            self.port,
            self.execute,
            time.monotonic() + budget,
            check_services=self.check_services,
        )
        if before != self.running():
            raise RuntimeError("service membership changed during the probe")
        print(assertion, flush=True)

    def deploy(self, budget, build_timeout, *, from_source=False):
        result = self.result
        if self.name in BLOCKED:
            result.update(outcome="blocked", reason=BLOCKED[self.name])
            return
        result["phase"] = "config"
        model = json.loads(self.compose("config", "--format", "json", capture=True))
        result["services"] = sorted(model["services"])
        result["phase"] = "runtime_config"
        self.compose("config", "--check-runtime", "-q")
        result["phase"] = "safety"
        local_inputs(self.file.parent, model)
        if self.name not in PORTS:
            raise RuntimeError("no application assertion")
        result["phase"] = "images"
        images = self.compose("config", "--images", capture=True).splitlines()
        services = self.compose("config", "--services", capture=True).splitlines()
        tags = dict(zip(services, images, strict=True))
        available = catalog(self.root)
        pulls, builds = [], []
        for service, definition in model["services"].items():
            tag = tags[service]
            if from_source and "build" in definition:
                builds.append(service)
            elif tag not in available and f"{tag}:latest" not in available:
                (builds if "build" in definition else pulls).append(service)
        result.update(pull=pulls, build=builds)
        if from_source and not builds:
            raise RuntimeError("source regression requires a local build")
        if pulls:
            result["phase"] = "pull"
            self.compose("pull", *pulls, timeout=900)
        if builds:
            result["phase"] = "build"
            self.compose(
                "build",
                *(["--no-cache"] if from_source else []),
                "--timeout",
                str(build_timeout),
                *builds,
                timeout=max(1200, build_timeout * 3),
            )
        available = catalog(self.root)
        result["images"] = {tag: available.get(tag) or available[f"{tag}:latest"] for tag in images}
        result["phase"] = "up"
        try:
            child = subprocess.run(
                [
                    "unshare",
                    "--user",
                    "--map-current-user",
                    "--net",
                    "--keep-caps",
                    "--",
                    sys.executable,
                    "-EsS",
                    str(Path(__file__).resolve()),
                    "--worker",
                    os.readlink("/proc/self/ns/net"),
                    str(self.binary),
                    str(self.root),
                    str(self.file),
                    str(len(services)),
                    str(budget),
                    json.dumps(
                        {
                            "default_memory_mib": self.default_memory_mib,
                            "spring_db_first": self.db_first,
                            "publish_udp": self.publish_udp,
                            "elk_search_first": self.search_first,
                            "guest_kernel": self.guest_kernel,
                        }
                    ),
                ],
                cwd=self.root,
                env=environment(self.root),
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
                timeout=2 * budget + 420,
            )
            with self.log.open("a") as stream:
                stream.write(child.stderr)
            lines = child.stdout.splitlines()
            if lines and lines[0] == "running":
                result["phase"] = "probe"
            if child.returncode or len(lines) != 2 or lines[0] != "running":
                raise RuntimeError(f"isolated {result['phase']} failed")
            result["check"] = lines[1]
        finally:
            if "check" not in result:
                try:
                    self.compose("logs", "--tail", "60", timeout=30)
                except (OSError, RuntimeError, subprocess.TimeoutExpired):
                    pass
            result["cleanup"] = "fail"
            self.compose("down", "-v", "-t", "5", timeout=180)
            if not cleaned(self.root):
                raise RuntimeError("residual containers, volumes or project networks")
            result["cleanup"] = "pass"
        result.update(outcome="pass", phase="complete")


def counts(results, selected, corpus):
    outcomes = Counter(r["outcome"] for r in results.values())
    return {
        "corpus": corpus,
        "selected": selected,
        "passed": outcomes["pass"],
        "failed": outcomes["fail"],
        "blocked": outcomes["blocked"],
        "not_run": corpus - len(results),
        "failures_by_phase": dict(
            Counter(r["phase"] for r in results.values() if r["outcome"] == "fail")
        ),
    }


def run_suite(
    binary,
    root,
    selected,
    budget,
    build_timeout,
    default_memory_mib=None,
    spring_db_first=False,
    publish_udp=False,
    elk_search_first=False,
    guest_kernel=None,
    *,
    from_source=False,
):
    files = {p.parent.name: p for p in sorted((root / "samples").glob("*/compose.y*ml"))}
    if len(files) != 39 or not cleaned(root):
        raise ValueError("expected all 39 samples and an empty deployment store")
    cases = list(dict.fromkeys(selected or files))
    if not set(cases) <= files.keys():
        raise ValueError("unknown project")
    (root / "home").mkdir(mode=0o700, exist_ok=True)
    (root / "logs").mkdir(mode=0o700, exist_ok=True)
    results = {}
    report = {
        "revision": REVISION,
        "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "runtime": "linux-kvm-loopback-netns",
        "guest_kernel": guest_kernel or "auto",
        "from_source": from_source,
        "timeout_seconds": budget,
        "build_run_timeout_seconds": build_timeout,
        "default_memory_mib_override": default_memory_mib,
        "spring_db_first": spring_db_first,
        "publish_udp": publish_udp,
        "elk_search_first": elk_search_first,
        "projects": results,
        "selected": cases,
    }
    output = root / "live-report.json"
    print(f"Report: {output}", flush=True)
    for name in cases:
        trial = Trial(
            binary,
            root,
            files[name],
            default_memory_mib,
            spring_db_first,
            publish_udp,
            elk_search_first,
            guest_kernel=guest_kernel,
        )
        result = trial.result
        started = time.monotonic()
        print(f"[{name}] starting", flush=True)
        try:
            trial.deploy(budget, build_timeout, from_source=from_source)
        except Exception as exc:
            result["outcome"] = "fail"
            if result["cleanup"] == "fail":
                result["phase"] = "cleanup"
            result["error"] = str(exc) if isinstance(exc, RuntimeError) else type(exc).__name__
        result["elapsed_seconds"] = round(time.monotonic() - started, 2)
        results[name] = result
        report["counts"] = counts(results, len(cases), len(files))
        temporary = output.with_suffix(".tmp")
        temporary.write_text(json.dumps(report, indent=2) + "\n")
        temporary.replace(output)
        print(
            f"[{name}] {result['outcome']} {result.get('phase', '')} cleanup={result['cleanup']}",
            flush=True,
        )
        if result["cleanup"] == "fail" or not cleaned(root):
            break
    return 0 if report["counts"]["passed"] == len(cases) else 1


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--archive", type=Path, required=True)
    parser.add_argument(
        "--from-source",
        action="store_true",
        help="require local build services and rebuild each without RUN cache reads",
    )
    parser.add_argument(
        "--guest-kernel",
        choices=["linux", "rust-native"],
        help="force Linux firmware or RNGK for builds and deployment (default: CLI selection)",
    )
    parser.add_argument(
        "--timeout", type=int, default=180, help="separate startup and HTTP budgets in seconds"
    )
    parser.add_argument("--build-timeout", type=int, default=300, help="seconds per Dockerfile RUN")
    parser.add_argument(
        "--default-memory-mib", type=int, help="override guest RAM for services without a limit"
    )
    parser.add_argument(
        "--spring-db-first",
        action="store_true",
        help="for spring-postgres only, wait for the PostgreSQL TCP listener before starting Spring",
    )
    parser.add_argument(
        "--publish-udp",
        action="store_true",
        help="allow UDP publications in the private network namespace",
    )
    parser.add_argument(
        "--elk-search-first",
        action="store_true",
        help="wait for Elasticsearch health before starting Logstash and Kibana",
    )
    selection = parser.add_mutually_exclusive_group(required=True)
    selection.add_argument("--case", action="append")
    selection.add_argument("--all", action="store_true")
    args = parser.parse_args()
    if sys.platform != "linux" or not all(
        1 <= t <= 1800 for t in (args.timeout, args.build_timeout)
    ):
        parser.error("requires Linux and a timeout of 1–1800 seconds")
    if args.default_memory_mib is not None and not 16 <= args.default_memory_mib <= 65536:
        parser.error("--default-memory-mib must be between 16 and 65536")
    work = HERE / ".work"
    work.mkdir(mode=0o700, exist_ok=True)
    root = Path(tempfile.mkdtemp(dir=work, prefix="awesome-"))
    unpack(args.archive, root / "samples")
    return run_suite(
        args.binary.resolve(strict=True),
        root,
        args.case,
        args.timeout,
        args.build_timeout,
        args.default_memory_mib,
        args.spring_db_first,
        args.publish_udp,
        args.elk_search_first,
        guest_kernel=args.guest_kernel,
        from_source=args.from_source,
    )


if __name__ == "__main__":
    if sys.argv[1:2] == ["--worker"]:
        namespace, executable, directory, compose, count, seconds, settings = sys.argv[2:]
        Trial(Path(executable), Path(directory), Path(compose), **json.loads(settings)).serve(
            namespace, int(count), int(seconds)
        )
    else:
        raise SystemExit(main())
