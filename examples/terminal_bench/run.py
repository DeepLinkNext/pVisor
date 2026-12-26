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

sys.path.insert(0, str(Path(__file__).resolve().parent / "replay"))
from corpus import GRADED_TRIAL, inventory
from replay import COMMAND_BUDGET, load_calls

HERE = Path(__file__).resolve().parent
REPLAY = HERE / "replay"
TASKS = HERE / "tasks"
BACKENDS = ("docker", "linux-fw", "rngk")
VERIFIER_SHA = "345c3bd09ab6f6fe8c8361a58c0a47bf0a13b3fcb38a5ac7824e44ff855e8f72"


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def save(path, data):
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(data, indent=2, ensure_ascii=False) + "\n")
    tmp.replace(path)


def checked_input(path, digest):
    if not path.is_file() or sha(path) != digest:
        raise ValueError(f"missing or changed input: {path}")


def trials(task):
    config = json.loads((task / "task.json").read_text())
    return selected_trials(config, inventory())


def selected_trials(config, pinned):
    """Keep the default first; an explicit list can only narrow the pinned cohort."""
    if "skip_reason" in config:
        return []
    first = config["trial"]
    if "image_trial" in config:
        if not first or first == ".." or Path(first).name != first or first in pinned:
            raise ValueError("expected a distinct local probe name")
        if "replay_trials" in config:
            raise ValueError("a local probe cannot select upstream trials")
        return [first]
    prefix = first.partition("__")[0] + "__"
    available = [key for key in pinned if key.startswith(prefix)]
    if first not in available:
        raise ValueError(f"unknown default trial: {first}")
    if "replay_trials" not in config:
        return [first, *(key for key in available if key != first)]
    selected = config["replay_trials"]
    if (
        not isinstance(selected, list)
        or not selected
        or selected[0] != first
        or any(key not in available for key in selected)
        or len(set(selected)) != len(selected)
    ):
        raise ValueError(f"invalid replay_trials for {first}")
    return selected


def fixtures(task, config):
    number = config["number"]
    if type(number) is not int or number < 1 or task.name != str(number):
        raise ValueError("task number does not match directory")
    return task / "trajectories"


def inputs(task, *, solution=False, trial=None):
    config = json.loads((task / "task.json").read_text())
    if "skip_reason" in config:
        raise ValueError(config["skip_reason"])
    default = config["trial"]
    pinned = inventory()
    if trial is None:
        trial = default
    if trial not in selected_trials(config, pinned):
        raise ValueError("trial does not belong to this task's selected inputs")
    config["trial"] = trial
    if trial != default:
        config.pop("pace_heredoc", None)
    image_trial = config.get("image_trial", trial)
    spec = pinned[image_trial]
    if "skip_reason" in spec:
        raise ValueError(spec["skip_reason"])
    if image_trial.partition("__")[0] in {"qemu-alpine-ssh", "qemu-startup"}:
        base = (HERE / "qemu.Dockerfile").read_text().splitlines()[0].removeprefix("FROM ")
        spec = dict(spec, cohort_image=spec["image"], image=base)
    if solution:
        config["outputs"].extend(config.get("solution_outputs", []))
    elif trial in config.get("checked_replay", {}):
        config["outputs"].extend(config["checked_replay"][trial])
    for name in config["outputs"]:
        if not name.startswith("/") or ".." in Path(name).parts:
            raise ValueError(f"expected an absolute guest file path: {name}")
    directory = fixtures(task, config)
    if solution or trial == GRADED_TRIAL:
        digest = config["solution_verifier_sha256"] if solution else VERIFIER_SHA
        checked_input(directory / "verifier.py.txt", digest)
    if solution:
        return config, spec, []
    entry = json.loads((directory / "manifest.json").read_text())[trial]
    if entry["source_sha256"] != config.get("probe_sha256", spec["sha256"]):
        raise ValueError(f"snapshot source mismatch: {trial}")
    trace = directory / trial / "replay.json"
    checked_input(trace, entry["sha256"])
    calls = load_calls(json.loads(trace.read_bytes()))
    if len(calls) != entry["calls"]:
        raise ValueError(f"snapshot call count mismatch: {trial}")
    spec = dict(spec, source_sha256=entry["source_sha256"], sha256=entry["sha256"])
    return config, spec, calls


def command(args, log, seconds):
    with log.open("ab") as stream:
        return subprocess.run(
            ["timeout", "-k", "15", str(seconds), *args], stdout=stream, stderr=subprocess.STDOUT
        ).returncode


def image_recipe(task, spec, *, solution):
    recipe = "FROM " + spec["image"] + "\n"
    if "cohort_image" in spec:
        recipe = (HERE / "qemu.Dockerfile").read_text()
        if not recipe.startswith("FROM " + spec["image"] + "\n"):
            raise ValueError("QEMU base image changed during preparation")
    recipe += (HERE / "tools.Dockerfile").read_text()
    extra = task / "prepare.Dockerfile"
    if extra.exists():
        recipe += "\n" + extra.read_text()
    dependencies = task / "solution.Dockerfile"
    if solution and dependencies.exists():
        recipe += "\n" + dependencies.read_text()
    return recipe


def prepare(
    task,
    spec,
    runtime,
    record,
    tag,
    cli,
    docker,
    *,
    solution=False,
    pull_timeout=900,
    build_timeout=900,
):
    context = runtime / "context"
    context.mkdir()
    recipe = image_recipe(task, spec, solution=solution)
    (context / "Dockerfile").write_text(recipe)
    (record / "Dockerfile").write_text(recipe)
    archive = runtime / "image.tar"
    memory = spec["memory"].replace("GiB", "g")
    steps = [
        ([cli, "image", "pull", spec["image"]], "pull", pull_timeout),
        (
            [
                cli,
                "image",
                "build",
                "--platform",
                "linux/amd64",
                "--memory",
                memory,
                "--timeout",
                "600",
                "--tag",
                tag,
                "--output",
                f"type=oci,dest={archive}",
                str(context),
            ],
            "build",
            build_timeout,
        ),
    ]
    if docker:
        steps.append(
            (["skopeo", "copy", f"oci-archive:{archive}", f"docker-daemon:{tag}"], "load", 600)
        )
    stages = {}
    for args, stage, limit in steps:
        print(task.name, stage, flush=True)
        start = time.monotonic()
        code = command(args, record / f"{stage}.log", limit)
        elapsed = round(time.monotonic() - start, 6)
        outcome = "ok" if code == 0 else "timeout" if code == 124 else "failed"
        if code < 0 or 128 < code < 192:
            outcome = "signal"
        stages[stage] = dict(exit=code, seconds=elapsed, limit=limit, outcome=outcome)
        save(record / "stages.json", stages)
        if code:
            raise RuntimeError(
                f"{stage} {outcome} (exit {code}, {elapsed}s, limit {limit}s); see {record}/{stage}.log"
            )
    with tarfile.open(archive) as tar:

        def blob(digest):
            return json.load(tar.extractfile("blobs/" + digest.replace(":", "/")))

        (manifest,) = json.load(tar.extractfile("index.json"))["manifests"]
        config = blob(blob(manifest["digest"])["config"]["digest"])
    if docker:
        (image,) = json.loads(subprocess.check_output(["docker", "image", "inspect", tag]))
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
            subprocess.run(
                [exe, "cp", source, "-"], stdout=buf, stderr=subprocess.PIPE, timeout=60, check=True
            )
            buf.seek(0)
            with tarfile.open(fileobj=buf) as tar:
                (member,) = tar.getmembers()
                if not member.isfile():
                    raise ValueError("not a regular file")
                with local.open("xb") as output:
                    shutil.copyfileobj(tar.extractfile(member), output)
    else:
        subprocess.run([exe, "cp", source, str(local)], capture_output=True, timeout=60, check=True)
    if local.is_symlink() or not local.is_file():
        raise ValueError("not a regular file")


def replay(
    backend, cli, tag, workspace, record, config, calls, *, sync_commands=False, solution=False
):
    dest = record / backend
    dest.mkdir()
    exe = "docker" if backend == "docker" else cli
    name = f"tb-{secrets.token_hex(8)}"
    os.environ["PVISOR_GUEST_KERNEL"] = "rust-native" if backend == "rngk" else "linux"
    graded = config["trial"] == GRADED_TRIAL
    args = [
        exe,
        "run",
        "--name",
        name,
        "--network",
        "none",
        "--cpus",
        config["cpus"],
        "--memory",
        config["memory"].replace("GiB", "g"),
        "--no-healthcheck",
        "-v",
        f"{workspace}:/inputs:ro",
        "--entrypoint",
        "/bin/bash",
        tag,
    ]
    checked = not solution and config["trial"] in config.get("checked_replay", {})
    if solution:
        args.append("/inputs/solution.sh")
        timeout = config.get("solution_timeout", 600)
        if type(timeout) is not int or timeout <= 0:
            raise ValueError("solution_timeout must be a positive integer in seconds")
    else:
        script = "checked-replay.sh" if checked else "guest-replay.sh"
        args.extend([f"/inputs/{script}", "--workspace", "/inputs", "--output", "/tmp/replay.json"])
        if not graded:
            args.append("--calls-only")
        timeout = math.ceil(config["wait"]) + 180 + len(calls)
        if config.get("pace_heredoc"):
            args.extend(["--pace-heredoc", config["pace_heredoc"]])
        if config.get("mode") == "checked-probe":
            args.append("--require-probe-exit")
            timeout += COMMAND_BUDGET
        elif sync_commands or checked:
            args.append("--sync-commands")
            timeout += COMMAND_BUDGET
    result = {"backend": backend, "complete": False, "calls": 0, "files": {}, "copy_errors": {}}
    print(config["trial"], backend, "start", flush=True)
    try:
        start = time.monotonic()
        result["exit"] = command(args, dest / "run.log", timeout)
        result["seconds"] = round(time.monotonic() - start, 6)
        state = json.loads(
            subprocess.check_output(
                [exe, "container", "inspect", name], timeout=30, stderr=subprocess.PIPE
            )
        )[0]["State"]
        save(dest / "state.json", state)
        actual = []
        if not solution:
            copy_file(exe, name, "/tmp/replay.json", dest / "replay.json")
            data = json.loads((dest / "replay.json").read_bytes())
            actual = data["calls"]
            result.update(calls=len(actual), reward=data.get("reward"))
        if sync_commands or checked or config.get("mode") == "checked-probe":
            result.update(
                command_sync_through=data["command_sync_through"],
                shell_checkpoints=sum("shell_status" in x for x in actual),
                shell_nonzero=sum(x["shell_status"] != 0 for x in actual if "shell_status" in x),
                last_shell_call=max(
                    (i for i, x in enumerate(actual, 1) if "shell_status" in x), default=None
                ),
                dispatch_only=sum(bool(x.get("dispatch_only")) for x in actual),
            )
        if actual:
            result["frame"] = hashlib.sha256(actual[-1]["terminal"].encode()).hexdigest()
        result["complete"] = (
            result["exit"] == 0
            and state["Status"] == "exited"
            and state["ExitCode"] == 0
            and len(actual) == len(calls)
            and all(
                x[k] == y[k]
                for x, y in zip(actual, calls)
                for k in ("step_id", "tool_call_id", "function_name")
            )
            and (solution or not graded or result["reward"] == 1)
        )
        for index, path in enumerate(config["outputs"]):
            local = dest / f"artifact-{index}"
            try:
                copy_file(exe, name, path, local)
                with local.open("rb") as stream:
                    result["files"][path] = hashlib.file_digest(stream, "sha256").hexdigest()
                if local.stat().st_size > config.get("artifact_limit_mib", 1) * 2**20:
                    local.unlink()
            except (OSError, ValueError, subprocess.SubprocessError) as exc:
                result["copy_errors"][path] = (getattr(exc, "stderr", None) or b"").decode(
                    errors="replace"
                )[-240:] or str(exc)
        if (solution or checked or config.get("mode") == "checked-probe") and result["copy_errors"]:
            result["complete"] = False
    except (OSError, KeyError, ValueError, subprocess.SubprocessError, tarfile.TarError) as exc:
        result["complete"] = False
        result["error"] = str(exc)
    finally:
        try:
            save(dest / "result.json", result)
        finally:
            if command([exe, "rm", "-f", name], dest / "cleanup.log", 60):
                raise RuntimeError(f"failed to remove {name}; see {dest}")
    progress = "solution" if solution else f"{result['calls']}/{len(calls)}"
    print(backend, progress, result.get("seconds"), result["complete"])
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


def stage(task, config, spec, workspace, solution):
    workspace.mkdir()
    directory = fixtures(task, config)
    if solution:
        shutil.copyfile(task / "solution.sh", workspace / "solution.sh")
        for name, digest in config.get("solution_inputs", {}).items():
            if (
                not name
                or Path(name).name != name
                or name in ("..", "solution.sh", "test_outputs.py")
            ):
                raise ValueError(f"invalid solution input: {name}")
            shutil.copyfile(directory / name, workspace / name)
            checked_input(workspace / name, digest)
    else:
        for path in [REPLAY / "replay.py", REPLAY / "guest-replay.sh"]:
            shutil.copyfile(path, workspace / path.name)
        if config["trial"] in config.get("checked_replay", {}):
            shutil.copyfile(task / "checked-replay.sh", workspace / "checked-replay.sh")
        shutil.copyfile(directory / config["trial"] / "replay.json", workspace / "trajectory.json")
        if sha(workspace / "trajectory.json") != spec["sha256"]:
            raise ValueError("trajectory changed during staging")
    if solution or config["trial"] == GRADED_TRIAL:
        digest = config["solution_verifier_sha256"] if solution else VERIFIER_SHA
        shutil.copyfile(directory / "verifier.py.txt", workspace / "test_outputs.py")
        if sha(workspace / "test_outputs.py") != digest:
            raise ValueError("verifier changed during staging")
    return {p.name: sha(p) for p in workspace.iterdir()}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("task", type=Path)
    parser.add_argument("backend", choices=(*BACKENDS, "all", "prepare"))
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--compare-sync-commands",
        action="store_true",
        help="Run a separate --sync-commands comparison on the same image",
    )
    mode.add_argument(
        "--solution",
        action="store_true",
        help="Run this task's solution.sh instead of replaying the agent",
    )
    mode.add_argument(
        "--all-trajectories",
        action="store_true",
        help="Replay every locally selected trajectory for this task, default first",
    )
    mode.add_argument(
        "--check-probe", action="store_true", help="Wait for a local probe's exit status"
    )
    args = parser.parse_args()
    if args.compare_sync_commands and args.backend != "all":
        parser.error("--compare-sync-commands requires run.sh")
    task = args.task.resolve()
    if args.solution and (args.backend == "prepare" or not (task / "solution.sh").is_file()):
        parser.error("--solution requires a runnable task with solution.sh")
    available = trials(task)
    if not available:
        reason = json.loads((task / "task.json").read_text())["skip_reason"]
        if args.backend == "prepare":
            print(f"Skipped: {reason}")
            return
        parser.error(reason)
    selected = available if args.all_trajectories else [None]
    batches = [inputs(task, solution=args.solution, trial=trial) for trial in selected]
    if args.check_probe and "image_trial" not in batches[0][0]:
        parser.error("--check-probe requires a local probe")
    if args.backend == "prepare":
        for config, _, calls in batches:
            print(config["trial"], len(calls), "calls verified")
        return
    binary = os.getenv("PVISOR_BIN", HERE.parents[1] / "target/debug/pvisor")
    cli = str(Path(binary).resolve(strict=True))
    arms = BACKENDS if args.backend == "all" else (args.backend,)
    work = task / ".work"
    work.mkdir(exist_ok=True)
    minimum = 16 if args.compare_sync_commands else 12
    if shutil.disk_usage(work).free < minimum * 2**30:
        raise SystemExit(f"At least {minimum} GiB of free space required")
    prefix = "solution-" if args.solution else "batch-" if args.all_trajectories else "run-"
    record = Path(tempfile.mkdtemp(prefix=prefix, dir=work))
    print(record, flush=True)
    binary_sha = sha(Path(cli))
    tag = "tb-verify:" + secrets.token_hex(10)
    with tempfile.TemporaryDirectory(dir=record, prefix="runtime-") as tmp:
        runtime = Path(tmp)
        os.environ.pop("PVISOR_REQUIRE_ROOT_WAL", None)
        os.environ.update(
            PVISOR_DOCKER_HOME=str(runtime / "containers"),
            PVISOR_IMAGE_STORE=str(runtime / "images"),
            PVISOR_RUN_HOME=str(runtime / "runs"),
            XDG_CACHE_HOME=str(runtime / "cache"),
            PVISOR_GUEST_KERNEL="linux",
        )
        attempts = []
        for index, (config, spec, calls) in enumerate(batches, 1):
            folder = record / config["trial"] if args.all_trajectories else record
            folder.mkdir(exist_ok=True)
            workspace = runtime / f"inputs-{index}"
            wait = sum(call["arguments"].get("duration", 0) for call in calls)
            summary = dict(
                config,
                **spec,
                selection=args.backend,
                mode="default",
                expected=len(calls),
                wait=round(wait, 3),
                binary_sha256=binary_sha,
                inputs=stage(task, config, spec, workspace, args.solution),
                runs=[],
            )
            if os.getenv("TB_ROUND"):
                summary["round"] = os.environ["TB_ROUND"]
            if args.solution:
                summary.update(selection="solution", mode="solution", backends=arms)
            if args.check_probe:
                summary["mode"] = "checked-probe"
            save(folder / "summary.json", summary)
            attempts.append((folder, summary, workspace, calls))
        folder, attempt, workspace, calls = attempts[0]
        try:
            manifest = prepare(
                task,
                batches[0][1],
                runtime,
                record,
                tag,
                cli,
                "docker" in arms,
                solution=args.solution,
                pull_timeout=attempt.get("pull_timeout", 900),
                build_timeout=attempt.get("build_timeout", 900),
            )
            if args.compare_sync_commands:
                diagnostic = Path(tempfile.mkdtemp(prefix="sync-", dir=work))
                attempts.append(
                    (
                        diagnostic,
                        dict(
                            attempt,
                            selection="sync-commands",
                            mode="--sync-commands",
                            baseline=record.name,
                            runs=[],
                        ),
                        workspace,
                        calls,
                    )
                )
            for folder, attempt, workspace, calls in attempts:
                attempt["manifest"] = manifest
                print(folder, attempt["mode"], flush=True)
                save(folder / "summary.json", attempt)
                for backend in arms:
                    if args.compare_sync_commands and shutil.disk_usage(work).free < 16 * 2**30:
                        raise RuntimeError("At least 16 GiB of free space required for comparison")
                    run = replay(
                        backend,
                        cli,
                        tag,
                        workspace,
                        folder,
                        attempt,
                        calls,
                        sync_commands=attempt["mode"] == "--sync-commands",
                        solution=args.solution,
                    )
                    if attempt["inputs"] != {p.name: sha(p) for p in workspace.iterdir()}:
                        raise RuntimeError("replay inputs changed")
                    if attempt["runs"]:
                        ref = attempt["runs"][0]
                        run["comparison"] = compare(ref, run, attempt["outputs"])
                        if not args.solution and ref["complete"] and run["complete"]:
                            run["frame_matches"] = ref["frame"] == run["frame"]
                    attempt["runs"].append(run)
                    save(folder / "summary.json", attempt)
        except Exception as exc:
            attempt["error"] = str(exc)
            save(folder / "summary.json", attempt)
            raise
        finally:
            if "docker" in arms:
                command(["docker", "image", "rm", "--no-prune", tag], record / "cleanup.log", 90)
    if not all(r["complete"] for _, attempt, _, _ in attempts for r in attempt["runs"]):
        raise SystemExit(1)


if __name__ == "__main__":
    main()
