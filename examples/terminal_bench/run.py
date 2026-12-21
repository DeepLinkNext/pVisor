"""Replay one pinned local Terminal-Bench trial on one or all backends."""

import argparse
import hashlib
import json
import math
import os
import secrets
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
REPLAY = HERE.parent / "pvisor/09-trajectory-replay"
sys.path.insert(0, str(REPLAY))
from corpus import GRADED_TRIAL, inventory
from replay import load_calls

BACKENDS = ("docker", "linux-fw", "rngk")
SOURCE = (
    "https://huggingface.co/datasets/harborframework/terminal-bench-2-leaderboard/"
    "resolve/572b2614be2c0cb2527e14f5b1e4026f1072e6c1/submissions/terminal-bench/"
    "2.0/terminus-2__AfterQuery-GPT-OSS-20B/new-s30-k5-dragon"
)
VERIFIER = (
    "https://raw.githubusercontent.com/harbor-framework/terminal-bench-2/"
    "69671fbaac6d67a7ef0dfec016cc38a64ef7a77c/regex-log/tests/test_outputs.py"
)
VERIFIER_SHA = "345c3bd09ab6f6fe8c8361a58c0a47bf0a13b3fcb38a5ac7824e44ff855e8f72"


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def save(path, data):
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n")
    tmp.replace(path)


def checked_input(path, digest, url, fetch):
    if not path.exists() and fetch:
        with tempfile.NamedTemporaryFile(dir=path.parent) as tmp:
            subprocess.run(["curl", "-fsSL", "--retry", "2", "--max-time", "120", url],
                           stdout=tmp, check=True)
            if sha(Path(tmp.name)) != digest:
                raise ValueError(f"download checksum mismatch: {path}")
            with path.open("xb") as dest:
                tmp.seek(0)
                shutil.copyfileobj(tmp, dest)
    if not path.is_file() or sha(path) != digest:
        raise ValueError(f"missing or changed input: {path}")


def inputs(task, fetch=True):
    config = json.loads((task / "task.json").read_text())
    trial = config["trial"]
    spec = inventory()[config.get("image_trial", trial)]
    if task.name != trial.split("__")[0]:
        raise ValueError("trial does not belong to this task")
    if "image_trial" in config:
        trace = task / "probe.json"
        spec["sha256"] = config["probe_sha256"]
        checked_input(trace, spec["sha256"], None, False)
    else:
        trace = task / "trajectory.json"
        checked_input(trace, spec["sha256"], f"{SOURCE}/{trial}/agent/trajectory.json", fetch)
    if trial == GRADED_TRIAL:
        checked_input(task / "test_outputs.py", VERIFIER_SHA, VERIFIER, fetch)
    calls = load_calls(json.loads(trace.read_bytes()))
    for name in config["outputs"]:
        if not name.startswith("/") or ".." in Path(name).parts:
            raise ValueError(f"expected an absolute guest file path: {name}")
    return config, spec, calls


def command(args, log, seconds):
    with log.open("ab") as stream:
        return subprocess.run(["timeout", "-k", "15", str(seconds), *args],
                              stdout=stream, stderr=subprocess.STDOUT).returncode


def prepare(task, spec, runtime, record, tag, cli, docker):
    context = runtime / "context"
    context.mkdir()
    recipe = "FROM " + spec["image"] + "\n" + (HERE / "tools.Dockerfile").read_text()
    extra = task / "prepare.Dockerfile"
    if extra.exists():
        recipe += "\n" + extra.read_text()
    (context / "Dockerfile").write_text(recipe)
    (record / "Dockerfile").write_text(recipe)
    archive = runtime / "image.tar"
    memory = spec["memory"].replace("GiB", "g")
    steps = [
        ([cli, "image", "pull", spec["image"]], "pull", 900),
        ([cli, "image", "build", "--platform", "linux/amd64", "--memory", memory,
          "--timeout", "600", "--tag", tag, "--output", f"type=oci,dest={archive}",
          str(context)], "build", 900),
    ]
    if docker:
        steps.append((["skopeo", "copy", f"oci-archive:{archive}", f"docker-daemon:{tag}"],
                      "load", 600))
    for args, stage, limit in steps:
        print(task.name, stage, flush=True)
        if command(args, record / f"{stage}.log", limit):
            raise RuntimeError(f"{stage} failed; see {record}/{stage}.log")
    with tarfile.open(archive) as tar:
        def blob(digest):
            return json.load(tar.extractfile("blobs/" + digest.replace(":", "/")))

        manifest, = json.load(tar.extractfile("index.json"))["manifests"]
        config = blob(blob(manifest["digest"])["config"]["digest"])
    if docker:
        image, = json.loads(subprocess.check_output(["docker", "image", "inspect", tag]))
        if image["RootFS"]["Layers"] != config["rootfs"]["diff_ids"] or any(
            (image["Config"].get(k) or None) != (config["config"].get(k) or None)
            for k in ("WorkingDir", "User", "Env")
        ):
            raise RuntimeError("Docker image differs from the prepared OCI image")
    archive.unlink()
    return manifest["digest"]


def copy_file(exe, container, remote, local):
    # Never extract a guest-controlled archive or follow a returned symlink.
    source = f"{container}:{remote}"
    if exe == "docker":
        with tempfile.TemporaryFile(dir=local.parent) as buf:
            subprocess.run([exe, "cp", source, "-"], stdout=buf, stderr=subprocess.PIPE,
                           timeout=60, check=True)
            buf.seek(0)
            with tarfile.open(fileobj=buf) as tar:
                member, = tar.getmembers()
                if not member.isfile():
                    raise ValueError("not a regular file")
                with local.open("xb") as output:
                    shutil.copyfileobj(tar.extractfile(member), output)
    else:
        subprocess.run([exe, "cp", source, str(local)], capture_output=True, timeout=60, check=True)
    if local.is_symlink() or not local.is_file():
        raise ValueError("not a regular file")


def replay(backend, cli, tag, workspace, record, config, spec, calls, wait):
    dest = record / backend
    dest.mkdir()
    exe = "docker" if backend == "docker" else cli
    name = f"tb-{secrets.token_hex(8)}"
    os.environ["PVISOR_GUEST_KERNEL"] = "rust-native" if backend == "rngk" else "linux"
    graded = config["trial"] == GRADED_TRIAL
    args = [exe, "run", "--name", name, "--network", "none", "--cpus", spec["cpus"],
            "--memory", spec["memory"].replace("GiB", "g"), "--no-healthcheck",
            "-v", f"{workspace}:/inputs:ro", "--entrypoint", "/bin/bash", tag,
            "/inputs/guest-replay.sh", "--workspace", "/inputs", "--output", "/tmp/replay.json"]
    if not graded:
        args.append("--calls-only")
    result = {"backend": backend, "complete": False, "calls": 0, "files": {}, "copy_errors": {}}
    print(config["trial"], backend, "start", flush=True)
    try:
        start = time.monotonic()
        result["exit"] = command(args, dest / "run.log", math.ceil(wait) + 180 + len(calls))
        result["seconds"] = round(time.monotonic() - start, 6)
        state = json.loads(subprocess.check_output(
            [exe, "container", "inspect", name], timeout=30, stderr=subprocess.PIPE))[0]["State"]
        save(dest / "state.json", state)
        copy_file(exe, name, "/tmp/replay.json", dest / "replay.json")
        data = json.loads((dest / "replay.json").read_bytes())
        actual = data["calls"]
        result.update(calls=len(actual), reward=data.get("reward"))
        if actual:
            result["frame"] = hashlib.sha256(actual[-1]["terminal"].encode()).hexdigest()
        result["complete"] = (
            result["exit"] == 0 and state["Status"] == "exited" and state["ExitCode"] == 0
            and len(actual) == len(calls)
            and all(x[k] == y[k] for x, y in zip(actual, calls)
                    for k in ("step_id", "tool_call_id", "function_name"))
            and (not graded or result["reward"] == 1)
        )
        for index, path in enumerate(config["outputs"]):
            local = dest / f"artifact-{index}"
            try:
                copy_file(exe, name, path, local)
                with local.open("rb") as stream:
                    result["files"][path] = hashlib.file_digest(stream, "sha256").hexdigest()
                if local.stat().st_size > 2**20:
                    local.unlink()
            except (OSError, ValueError, subprocess.SubprocessError) as exc:
                result["copy_errors"][path] = (getattr(exc, "stderr", None) or b"").decode(
                    errors="replace")[-240:] or str(exc)
    except (OSError, KeyError, ValueError, subprocess.SubprocessError, tarfile.TarError) as exc:
        result["error"] = str(exc)
    finally:
        save(dest / "result.json", result)
        if command([exe, "rm", "-f", name], dest / "cleanup.log", 60):
            raise RuntimeError(f"failed to remove {name}; see {dest}")
    print(backend, result["calls"], "/", len(calls), result.get("seconds"), result["complete"])
    return result


def compare(ref, run, outputs):
    if not ref["complete"] or not run["complete"]:
        return "incomplete"
    common = ref["files"].keys() & run["files"].keys()
    if any(ref["files"][k] != run["files"][k] for k in common):
        return "files differ"
    if outputs:
        if len(common) == len(outputs):
            return "files match"
        return f"files unverified ({len(common)}/{len(outputs)} matched)"
    return "no target files"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("task", type=Path)
    parser.add_argument("backend", choices=(*BACKENDS, "all", "prepare"))
    args = parser.parse_args()
    task = args.task.resolve()
    config, spec, calls = inputs(task)
    if args.backend == "prepare":
        print(config["trial"], len(calls), "calls verified")
        return
    binary = os.getenv("PVISOR_BIN", HERE.parents[1] / "target/debug/pvisor")
    cli = str(Path(binary).resolve(strict=True))
    arms = BACKENDS if args.backend == "all" else (args.backend,)
    work = task / ".work"
    work.mkdir(exist_ok=True)
    if shutil.disk_usage(work).free < 12 * 2**30:
        raise SystemExit("At least 12 GiB of free space required")
    record = Path(tempfile.mkdtemp(prefix="run-", dir=work))
    print(record, flush=True)
    wait = sum(call["arguments"].get("duration", 0) for call in calls)
    summary = dict(config, **spec, selection=args.backend, expected=len(calls), wait=round(wait, 3),
                   binary_sha256=sha(Path(cli)), runs=[])
    save(record / "summary.json", summary)
    tag = "tb-verify:" + secrets.token_hex(10)
    with tempfile.TemporaryDirectory(dir=record, prefix="runtime-") as tmp:
        runtime = Path(tmp)
        os.environ.pop("PVISOR_REQUIRE_ROOT_WAL", None)
        os.environ.update(PVISOR_DOCKER_HOME=str(runtime / "containers"),
                          PVISOR_IMAGE_STORE=str(runtime / "images"),
                          PVISOR_RUN_HOME=str(runtime / "runs"), XDG_CACHE_HOME=str(runtime / "cache"),
                          PVISOR_GUEST_KERNEL="linux")
        workspace = runtime / "inputs"
        workspace.mkdir()
        for path in [REPLAY / "replay.py", REPLAY / "guest-replay.sh"]:
            shutil.copyfile(path, workspace / path.name)
        trace = task / ("probe.json" if "image_trial" in config else "trajectory.json")
        shutil.copyfile(trace, workspace / "trajectory.json")
        if config["trial"] == GRADED_TRIAL:
            shutil.copyfile(task / "test_outputs.py", workspace / "test_outputs.py")
        summary["inputs"] = {p.name: sha(p) for p in workspace.iterdir()}
        if summary["inputs"]["trajectory.json"] != spec["sha256"]:
            raise ValueError("trajectory changed during staging")
        if config["trial"] == GRADED_TRIAL and summary["inputs"]["test_outputs.py"] != VERIFIER_SHA:
            raise ValueError("verifier changed during staging")
        try:
            summary["manifest"] = prepare(task, spec, runtime, record, tag, cli, "docker" in arms)
            for backend in arms:
                run = replay(backend, cli, tag, workspace, record, config, spec, calls, wait)
                if summary["inputs"] != {p.name: sha(p) for p in workspace.iterdir()}:
                    raise RuntimeError("replay inputs changed")
                if summary["runs"]:
                    ref = summary["runs"][0]
                    run["comparison"] = compare(ref, run, config["outputs"])
                    if ref["complete"] and run["complete"]:
                        run["frame_matches"] = ref["frame"] == run["frame"]
                summary["runs"].append(run)
                save(record / "summary.json", summary)
        except Exception as exc:
            summary["error"] = str(exc)
            save(record / "summary.json", summary)
            raise
        finally:
            if "docker" in arms:
                command(["docker", "image", "rm", "--no-prune", tag], record / "cleanup.log", 90)
    if not all(r["complete"] for r in summary["runs"]):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
