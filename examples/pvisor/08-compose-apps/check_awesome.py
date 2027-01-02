"""Measure unmodified Awesome Compose inputs without starting workloads."""

import argparse
import hashlib
import json
import subprocess
import tarfile
import tempfile
from pathlib import Path

REVISION = "2fee7d3e736cd8a6576bdbc8ac8b85508b5f5959"
ARCHIVE_SHA256 = "d36aee5857e39502a4ae7c65ace7c98d64c229ea21b76e0e114cce9dc29d4894"


def unpack(archive, root):
    with archive.open("rb") as stream:
        if hashlib.sha256(stream.read()).hexdigest() != ARCHIVE_SHA256:
            raise ValueError(f"expected the pinned awesome-compose archive at {REVISION}")
        stream.seek(0)
        root.mkdir(mode=0o700)
        with tarfile.open(fileobj=stream, mode="r:gz") as source:
            for entry in source:
                relative = Path(entry.name).relative_to(f"awesome-compose-{REVISION}")
                if ".." in relative.parts or not (entry.isfile() or entry.isdir()):
                    raise ValueError(f"unexpected archive entry: {entry.name}")
                target = root / relative
                if entry.isdir():
                    target.mkdir(parents=True, exist_ok=True)
                    continue
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes(source.extractfile(entry).read())
                target.chmod(0o755 if entry.mode & 0o111 else 0o644)
        # Non-root services traverse bind directories even under a private host umask.
        for directory in root.rglob("*"):
            if directory.is_dir():
                directory.chmod(0o755)


def measure(root, binary, reference, publish_udp=False, guest_caps=()):
    samples = root / "samples"
    compose = [binary, "compose"]
    if publish_udp:
        compose.append("--publish-udp")
    for cap in guest_caps:
        compose.extend(["--allow-guest-cap", cap])
    env = {
        "HOME": str(root),
        "PATH": "/usr/bin:/bin",
        "DOCKER_HOST": f"unix://{root}/disabled.sock",
        "PVISOR_DOCKER_HOME": str(root / "store"),
        "PVISOR_IMAGE_STORE": str(root / "images"),
        "PVISOR_RUN_HOME": str(root / "runs"),
    }

    def run(cwd, *args):
        return subprocess.run(args, cwd=cwd, env=env, capture_output=True, timeout=20)

    def check(cwd, *args):
        result = run(cwd, *args)
        if not result.returncode:
            return None
        error = result.stderr.decode(errors="replace").strip().replace(str(root), "<root>")
        return error[:400] or f"exit {result.returncode}"

    projects = {}
    builds = {}
    exports = {}
    imports = {}
    for path in sorted(samples.glob("*/compose.y*ml")):
        cwd = path.parent
        name = cwd.name
        config = ["-f", path.name, "config", "--format", "json"]
        upstream = run(cwd, reference, *config)
        upstream.check_returncode()
        services = json.loads(upstream.stdout)["services"]
        local = run(cwd, *compose, *config)
        error = local.stderr.decode(errors="replace").strip().replace(str(root), "<root>")
        projects[name] = {
            "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
            "services": len(services),
            "requires_build": any(s.get("build") for s in services.values()),
            "config": (error[:400] or f"exit {local.returncode}") if local.returncode else None,
            "runtime_config": check(
                cwd, *compose, "-f", path.name, "config", "-q", "--check-runtime"
            ),
        }
        if not local.returncode:
            resolved = json.loads(local.stdout)
            if set(resolved["services"]) != set(services):
                raise ValueError(f"service inventory changed: {name}")
            output = root / "resolved.json"
            output.write_bytes(local.stdout)
            exports[name] = check(cwd, reference, "-f", output, "config", "-q")
            output.write_bytes(upstream.stdout)
            imports[name] = check(cwd, *compose, "-f", output, "config", "-q")
        for key, service in services.items():
            build = service.get("build")
            if not build:
                continue
            context = Path(build["context"]).resolve()
            definition = (context / build["dockerfile"]).resolve()
            if not context.is_relative_to(cwd) or not definition.is_relative_to(cwd):
                raise ValueError(f"nonlocal build input: {name}/{key}")
            args = [binary, "build", "--check", "-f", definition]
            if build.get("target"):
                args.extend(["--target", build["target"]])
            for arg, value in build.get("args", {}).items():
                if value is not None:
                    args.extend(["--build-arg", f"{arg}={value}"])
            builds[f"{name}/{key}"] = check(cwd, *args, context)
        if projects[name]["requires_build"] and not local.returncode:
            projects[name]["build"] = check(cwd, *compose, "-f", path.name, "build", "--check")

    if (
        len(projects) != 39
        or len(builds) != 36
        or sum(item["services"] for item in projects.values()) != 81
        or sum(item["requires_build"] for item in projects.values()) != 27
    ):
        raise ValueError("incomplete Awesome Compose inventory")
    if any((root / key).exists() for key in ["store", "images", "runs"]):
        raise ValueError("read-only check initialized storage")
    return {
        "revision": REVISION,
        "publish_udp": publish_udp,
        "allowed_guest_caps": list(guest_caps),
        "reference": run(root, reference, "version").stdout.decode().strip(),
        "binary_sha256": hashlib.sha256(binary.read_bytes()).hexdigest(),
        "projects": projects,
        "standalone_builds": builds,
        "docker_reads_export": exports,
        "pvisor_reads_export": imports,
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--docker-compose", required=True, type=Path)
    parser.add_argument("--archive", required=True, type=Path)
    parser.add_argument("--publish-udp", action="store_true")
    parser.add_argument(
        "--allow-guest-cap",
        action="append",
        default=[],
        choices=["NET_ADMIN", "SYS_NICE", "SYS_TIME"],
    )
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory).resolve()
        unpack(args.archive, root / "samples")
        report = measure(
            root,
            args.binary.resolve(),
            args.docker_compose.resolve(),
            args.publish_udp,
            args.allow_guest_cap,
        )
    groups = {
        "config": [item["config"] for item in report["projects"].values()],
        "runtime_config": [item["runtime_config"] for item in report["projects"].values()],
        "project_preflight": [
            item["config"] or item.get("build") for item in report["projects"].values()
        ],
        "all_build_projects": [
            item["config"] or item["build"]
            for item in report["projects"].values()
            if item["requires_build"]
        ],
        "compose_build": [item["build"] for item in report["projects"].values() if "build" in item],
        "standalone_build": list(report["standalone_builds"].values()),
        "docker_reads_export": list(report["docker_reads_export"].values()),
        "pvisor_reads_export": list(report["pvisor_reads_export"].values()),
    }
    report["counts"] = {
        name: {"passed": errors.count(None), "total": len(errors)}
        for name, errors in groups.items()
    }
    print(json.dumps(report, indent=2, ensure_ascii=False))


if __name__ == "__main__":
    main()
