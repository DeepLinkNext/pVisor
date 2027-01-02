"""Plan and verify the pinned Awesome Compose source-build regression."""

import argparse
import json
import sys
import tempfile
from pathlib import Path

import deploy_awesome as live

# Monday through Sunday. Keep heavyweight rebuilds on separate workers.
WEEK = (
    ("flask-redis", "nginx-golang", "sparkjava", "angular"),
    ("react-rust-postgres", "nginx-flask-mongo", "apache-php"),
    ("react-java-mysql", "nginx-nodejs-redis", "fastapi"),
    ("nginx-aspnet-mysql", "react-nginx", "flask"),
    ("spring-postgres", "nginx-wsgi-flask", "react-express-mongodb"),
    ("sparkjava-mysql", "nginx-golang-postgres", "vuejs"),
    ("react-express-mysql", "nginx-flask-mysql", "nginx-golang-mysql", "django"),
)
PROJECTS = tuple(name for group in WEEK for name in group)

# Independent of the candidate's `compose config` output. A dropped build
# section must not turn a source regression into a passing image-only test.
BUILD_SERVICES = {
    "angular": {"web"},
    "apache-php": {"web"},
    "django": {"web"},
    "fastapi": {"api"},
    "flask": {"web"},
    "flask-redis": {"web"},
    "nginx-aspnet-mysql": {"backend", "proxy"},
    "nginx-flask-mongo": {"backend"},
    "nginx-flask-mysql": {"backend", "proxy"},
    "nginx-golang": {"backend"},
    "nginx-golang-mysql": {"backend"},
    "nginx-golang-postgres": {"backend"},
    "nginx-nodejs-redis": {"nginx", "web1", "web2"},
    "nginx-wsgi-flask": {"flask-app", "nginx-proxy"},
    "react-express-mongodb": {"backend", "frontend"},
    "react-express-mysql": {"backend", "frontend"},
    "react-java-mysql": {"backend", "frontend"},
    "react-nginx": {"frontend"},
    "react-rust-postgres": {"backend", "frontend"},
    "sparkjava": {"sparkjava"},
    "sparkjava-mysql": {"backend"},
    "spring-postgres": {"backend"},
    "vuejs": {"web"},
}


def verify(report, project):
    """Never accept image-only runs, skipped probes or incomplete teardown."""
    if (
        report["selected"] != [project]
        or report["revision"] != live.REVISION
        or report["guest_kernel"] != "rust-native"
        or report["from_source"] is not True
        or report["counts"]["passed"] != 1
        or list(report["projects"]) != [project]
    ):
        raise ValueError("wrong source regression scope or unsuccessful run")
    result = report["projects"][project]
    if not (
        result["outcome"] == "pass"
        and result["phase"] == "complete"
        and result["cleanup"] == "pass"
        and set(result["build"]) == BUILD_SERVICES[project]
        and result["check"]
        and set(result["build"]) <= set(result["services"])
    ):
        raise ValueError("missing local build, application probe or cleanup evidence")


def run(binary, archive, project, output):
    if output.exists():
        raise ValueError("use a new report path")
    with tempfile.TemporaryDirectory(prefix="compose-source-") as directory:
        root = Path(directory).resolve()
        live.unpack(archive, root / "samples")
        status = live.run_suite(
            binary.resolve(strict=True),
            root,
            [project],
            600,
            900,
            default_memory_mib=2048,
            spring_db_first=project == "spring-postgres",
            guest_kernel="rust-native",
            from_source=True,
        )
        report = json.loads((root / "live-report.json").read_bytes())
        try:
            if not status:
                verify(report, project)
                if not live.cleaned(root):
                    raise RuntimeError("source regression left project resources behind")
        except (KeyError, TypeError, ValueError, RuntimeError):
            report["source_gate"] = "invalid evidence or residual resources"
            status = 1
        else:
            report["source_gate"] = "fail" if status else "pass"
        # Logs, configuration, application output and stores stay private.
        for result in report["projects"].values():
            result.pop("error", None)
        with output.open("x") as stream:
            json.dump(report, stream, indent=2)
        print(f"{project}: {report['source_gate']}", flush=True)
    return status


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    plan = commands.add_parser("plan")
    plan.add_argument("--day", type=int, choices=range(1, 8))
    case = commands.add_parser("run")
    case.add_argument("--binary", type=Path, required=True)
    case.add_argument("--archive", type=Path, required=True)
    case.add_argument("--project", choices=PROJECTS, required=True)
    case.add_argument("--output", type=Path, required=True)
    args = parser.parse_args()
    if args.command == "plan":
        print(json.dumps(PROJECTS if args.day is None else WEEK[args.day - 1]))
        return 0
    return run(args.binary, args.archive, args.project, args.output)


if __name__ == "__main__":
    sys.exit(main())
