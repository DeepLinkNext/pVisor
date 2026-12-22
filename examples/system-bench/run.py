"""Prepare one toolchain image and compare offline upstream builds and tests."""

import argparse
import hashlib
import json
import os
import secrets
import shutil
import subprocess
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
WORK = HERE / ".work"
CLI = Path(os.environ.get("PVISOR_BIN", HERE.parents[1] / "target/debug/pvisor")).resolve()
BACKENDS = ("docker", "linux-fw", "rngk")
SOURCES = json.loads((HERE / "sources.json").read_bytes())
SUITES = tuple(SOURCES)


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def save(path, data):
    path.write_text(json.dumps(data, indent=2) + "\n")


def archives(names):
    for name in names:
        spec = SOURCES[name]
        yield name, spec
        if "tests" in spec:
            yield name + "-tests", spec["tests"]


def check_sources(names, download=False):
    directory = WORK / "sources"
    directory.mkdir(exist_ok=True)
    for name, spec in archives(names):
        archive = directory / name
        if not archive.exists() and download:
            temp = directory / (name + ".part")
            subprocess.run(
                ["curl", "-fsSL", "--max-time", "900", "--retry", "2", "-o", temp, spec["url"]],
                check=True,
            )
            if digest(temp) != spec["sha256"]:
                raise ValueError(f"download checksum mismatch: {name}")
            temp.replace(archive)
        if digest(archive) != spec["sha256"]:
            raise ValueError(f"source checksum mismatch: {name}")


def image_info(exe, tag):
    result = subprocess.check_output([exe, "image", "inspect", tag], timeout=60)
    info = json.loads(result)[0]
    fs = info["RootFS"]
    return dict(
        layers=fs.get("Layers") or fs.get("diff_ids"),
        config={k: info["Config"].get(k) or None for k in ("User", "Env", "WorkingDir")},
    )


def register(tag, recipe):
    image = image_info(CLI, tag)
    if not image["layers"] or image != image_info("docker", tag):
        raise ValueError("Docker and pVisor image layers or configuration differ")
    save(WORK / "image.json", dict(tag=tag, recipe=digest(recipe), image=image))
    print(tag)


def prepare():
    check_sources(SUITES, download=True)
    receipt = WORK / "image.json"
    if receipt.exists():
        saved = json.loads(receipt.read_bytes())
        if saved["recipe"] == digest(HERE / "Dockerfile"):
            try:
                if all(image_info(exe, saved["tag"]) == saved["image"] for exe in (CLI, "docker")):
                    print("Using prepared image", saved["tag"])
                    return
            except subprocess.CalledProcessError:
                pass
    with tempfile.TemporaryDirectory(dir=WORK) as tmp:
        root = Path(tmp)
        context = root / "context"
        context.mkdir()
        shutil.copyfile(HERE / "Dockerfile", context / "Dockerfile")
        archive = root / "image.tar"
        tag = "system-bench:" + secrets.token_hex(8)
        subprocess.run(
            [
                CLI,
                "image",
                "build",
                "--cpus",
                "2",
                "--memory",
                "4g",
                "--timeout",
                "1500",
                "-t",
                tag,
                "--output",
                f"type=oci,dest={archive}",
                context,
            ],
            check=True,
            timeout=3900,
        )
        subprocess.run(
            ["skopeo", "copy", f"oci-archive:{archive}", f"docker-daemon:{tag}"],
            check=True,
            timeout=600,
        )
        register(tag, context / "Dockerfile")


def read_results(log, names):
    expected = [(name, phase) for name in names for phase in ("extract", "build", "test")]
    with log.open("rb") as stream:
        events = [json.loads(line[7:]) for line in stream if line.startswith(b"SYSTEM:")]
    if [(e["suite"], e["phase"]) for e in events] != expected:
        raise ValueError("incomplete or out-of-order stages")
    for event in events:
        if (
            event["exit"] != 0
            or event.get("signal_diagnostic")
            or (event["phase"] == "test" and event["checks"] <= 0)
        ):
            raise ValueError(f"failed or empty: {event['suite']} {event['phase']}")
    return events


def verify(record):
    summary = json.loads((record / "summary.json").read_bytes())
    names = summary["suites"]
    if not names or set(names) - set(SUITES) or len(names) != len(set(names)):
        raise ValueError("invalid suite list")
    for name, spec in archives(names):
        if summary["inputs"].get(name) != spec["sha256"]:
            raise ValueError(f"source mismatch: {name}")
    if summary["backends"] != list(BACKENDS):
        raise ValueError("verification requires a three-backend record")
    counts = {}
    for backend in BACKENDS:
        if summary["exit"].get(backend) != 0:
            raise ValueError(f"{backend}: failed or missing run")
        events = read_results(record / f"{backend}.log", names)
        counts[backend] = [e["checks"] for e in events if e["phase"] == "test"]
    if any(v != counts["docker"] for v in counts.values()):
        raise ValueError(f"test counts differ: {counts}")
    print("PASS", dict(zip(names, counts["docker"], strict=True)))


def backend_env(backend, names):
    kernel = "rust-native" if backend == "rngk" else "linux"
    env = dict(os.environ, PVISOR_GUEST_KERNEL=kernel)
    if backend == "linux-fw" and any(SOURCES[n].get("requires_writeback") for n in names):
        env.setdefault("PVISOR_VM_FS_WRITEBACK", "1")
    return env


def run(names, backends):
    check_sources(names)
    receipt = json.loads((WORK / "image.json").read_bytes())
    if receipt["recipe"] != digest(HERE / "Dockerfile"):
        raise ValueError("Dockerfile changed; run prepare")
    record = Path(tempfile.mkdtemp(prefix="run-", dir=WORK))
    print(record, flush=True)
    summary = dict(suites=names, backends=backends, image=receipt, exit={})
    if backends != ["docker"]:
        summary["binary_sha256"] = digest(CLI)
    with tempfile.TemporaryDirectory(dir=record) as tmp:
        inputs = Path(tmp)
        for source in [HERE / "guest.py", HERE / "sources.json"]:
            shutil.copyfile(source, inputs / source.name)
        for name, _ in archives(names):
            shutil.copyfile(WORK / "sources" / name, inputs / name)
        for name in names:
            shutil.copyfile(HERE / "tasks" / f"{name}.sh", inputs / f"{name}.sh")
        summary["inputs"] = {p.name: digest(p) for p in inputs.iterdir()}
        for name, spec in archives(names):
            if summary["inputs"][name] != spec["sha256"]:
                raise ValueError(f"staged source mismatch: {name}")
        save(record / "summary.json", summary)
        for backend in backends:
            print(backend, flush=True)
            exe = "docker" if backend == "docker" else str(CLI)
            if image_info(exe, receipt["tag"]) != receipt["image"]:
                raise ValueError("prepared image changed; run prepare")
            env = backend_env(backend, names)
            if backend == "linux-fw":
                summary["linux_fw_writeback"] = env.get("PVISOR_VM_FS_WRITEBACK", "0") != "0"
            name = "sb-" + secrets.token_hex(8)
            log = record / f"{backend}.log"
            args = [
                exe,
                "run",
                "--rm",
                "--name",
                name,
                "--network",
                "none",
                "--cpus",
                "2",
                "--memory",
                "4g",
                "-v",
                f"{inputs}:/inputs:ro",
                "--entrypoint",
                "/usr/bin/python3",
                receipt["tag"],
                "-I",
                "-B",
                "/inputs/guest.py",
                *names,
            ]
            with log.open("wb") as stream:
                try:
                    code = subprocess.run(
                        args,
                        env=env,
                        stdout=stream,
                        stderr=subprocess.STDOUT,
                        timeout=120 + 5460 * len(names),
                    ).returncode
                except subprocess.TimeoutExpired:
                    subprocess.run([exe, "rm", "-f", name], timeout=60, check=False)
                    code = 124
            summary["exit"][backend] = code
            save(record / "summary.json", summary)
            with log.open("rb") as stream:
                for line in stream:
                    if line.startswith(b"SYSTEM:"):
                        print(line.decode().strip(), flush=True)
            if code:
                print(f"{backend} failed ({code}), see {log}", flush=True)
    if len(backends) == 3:
        verify(record)
    elif code:
        raise ValueError("single-backend run failed")
    else:
        read_results(log, names)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=("prepare", "verify", "all", "list", *BACKENDS))
    parser.add_argument("--resident", action="store_true", help="share one guest across suites")
    parser.add_argument("arguments", nargs="*")
    args = parser.parse_intermixed_args()
    if args.mode == "list":
        for name, spec in SOURCES.items():
            print(name, spec["language"], spec["directory"])
        return
    if args.mode == "verify":
        if len(args.arguments) != 1:
            parser.error("verify requires a run directory")
        verify(Path(args.arguments[0]))
        return
    WORK.mkdir(exist_ok=True)
    os.environ.update(
        PVISOR_IMAGE_STORE=str(WORK / "images"),
        PVISOR_DOCKER_HOME=str(WORK / "containers"),
        PVISOR_GUEST_KERNEL="linux",
    )
    if args.mode == "prepare":
        if args.arguments:
            parser.error("prepare does not take suite names")
        prepare()
        return
    names = args.arguments or list(SUITES)
    if set(names) - set(SUITES) or len(names) != len(set(names)):
        parser.error("choose distinct suites: " + ", ".join(SUITES))
    failed = []
    for group in [names] if args.resident else [[name] for name in names]:
        try:
            run(group, list(BACKENDS) if args.mode == "all" else [args.mode])
        except (OSError, ValueError, subprocess.SubprocessError) as exc:
            print(group, exc, flush=True)
            failed.extend(group)
    if failed:
        raise ValueError(f"incomplete or different: {failed}")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as exc:
        raise SystemExit(f"system-bench: {exc}") from exc
