"""Example worker adapter over the pVisor CLI; not a public pVisor SDK."""

import fcntl
import hashlib
import json
import os
import secrets
import shutil
import subprocess
import tempfile
from pathlib import Path

EXAMPLE = Path(__file__).resolve().parent
STEP_FIELDS = ("step", "tool_call_id", "command", "exit_code", "stdout", "stderr", "timed_out")


class ExecutionError(RuntimeError):
    """Sandbox setup, runner or feedback-collection failure; not a tool verdict."""


def check_cli(binary):
    """Check the full feedback and cleanup path before creating a task."""
    required = {
        "run": ("--config", "--rootfs", "--memory", "--stage", "--mount"),
        "review": ("--json",),
        "inspect": ("--files",),
        "drop": ("--reviewed",),
    }
    hint = f"Set PVISOR_BIN to a current pVisor build (checked {binary})."
    try:
        report = json.loads(
            subprocess.check_output([binary, "--capabilities"], stderr=subprocess.PIPE, timeout=10)
        )
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        raise ExecutionError(f"Cannot query CLI --capabilities. {hint}") from error
    if not (
        isinstance(report, dict)
        and report.get("operation") == "capabilities"
        and report.get("schema_version") == 1
    ):
        raise ExecutionError(f"Unsupported CLI capability report. {hint}")
    missing = []
    for command, flags in required.items():
        supported = report.get(command)
        for flag in flags:
            if not isinstance(supported, list) or flag not in supported:
                missing.append(f"{command} {flag}")
    if missing:
        raise ExecutionError(f"CLI does not advertise {', '.join(missing)}. {hint}")


def validate_steps(expected, received):
    if not isinstance(received, list) or not received or len(received) != len(expected):
        raise ValueError("Expected one result per tool call")
    call_ids = set()
    step_ids = set()
    for index, (request, result) in enumerate(zip(expected, received, strict=True)):
        if not isinstance(result, dict):
            raise ValueError(f"Invalid feedback at position {index}")
        step = result.get("step")
        call = result.get("tool_call_id")
        if (
            type(step) is not int
            or not isinstance(call, str)
            or not call
            or not isinstance(result.get("command"), str)
            or step in step_ids
            or call in call_ids
            or any(result[key] != request[key] for key in ("step", "tool_call_id", "command"))
        ):
            raise ValueError(f"Mismatched tool identity at position {index}")
        step_ids.add(step)
        call_ids.add(call)
        if not all(isinstance(result.get(key), str) for key in ("stdout", "stderr")):
            raise ValueError(f"Missing or invalid output at position {index}")
        timeout = result.get("timed_out")
        code = result["exit_code"]
        if timeout is True and code is None:
            continue
        if timeout is not False or type(code) is not int:
            raise ValueError(f"Inconsistent tool status at position {index}")


def find_cli():
    pvisor = shutil.which(os.environ.get("PVISOR_BIN", "pvisor"))
    if not pvisor:
        raise ExecutionError(
            "pvisor is not installed or is not on PATH; see the installation guide"
        )
    pvisor = str(Path(pvisor).absolute())
    check_cli(pvisor)
    return pvisor


def atomic_json(path, value):
    stream = tempfile.NamedTemporaryFile(dir=path.parent, suffix=".tmp", mode="w", delete=False)
    pending = Path(stream.name)
    try:
        with stream:
            json.dump(value, stream, indent=2)
            stream.flush()
            os.fsync(stream.fileno())
        pending.replace(path)
    finally:
        pending.unlink(missing_ok=True)


def validate_review(bundle, guest, root):
    run = bundle.get("run") if isinstance(bundle, dict) else None
    if not isinstance(run, dict) or not all(
        isinstance(run.get(key), str) and run[key] for key in ("run_id", "execution_id")
    ):
        raise ExecutionError(f"Missing execution identity; records retained at {root}")
    if (
        run.get("state") != "completed"
        or type(run.get("exit_code")) is not int
        or run["exit_code"] != 0
    ):
        raise ExecutionError(f"VM or task preparation failed; records retained at {root}")
    review = bundle.get("review_context")
    if (
        not isinstance(review, dict)
        or review.get("session_id") != run["run_id"]
        or review.get("execution_id") != run["execution_id"]
        or run.get("command") != guest
    ):
        raise ExecutionError(f"Review does not match this task attempt; records retained at {root}")
    return run, review.get("review_id")


def validated_steps(task, result, request_id, task_sha256):
    if (
        not isinstance(result, dict)
        or result.get("request_id") != request_id
        or result.get("task_sha256") != task_sha256
    ):
        raise ValueError("Feedback does not match this task attempt")
    validate_steps(task["steps"], result["steps"])
    return [{key: step[key] for key in STEP_FIELDS} for step in result["steps"]]


def build_sample(root, task, request_id, task_sha256, run, steps):
    return {
        "request_id": request_id,
        "task_sha256": task_sha256,
        "task_id": task["task_id"],
        "sample_id": root.name,
        "records_dir": str(root),
        "session_id": run["run_id"],
        "execution_id": run["execution_id"],
        "requested_image": task["image"],
        "base_commit": task["base_commit"],
        "candidate_patch_sha256": task["candidate_patch_sha256"],
        "steps": steps,
    }


def cleanup(root, sample, review_id, cli, *, discarded=False):
    passed = all(s["exit_code"] == 0 and not s["timed_out"] for s in sample["steps"])
    state = {
        "request_id": sample["request_id"],
        "session_id": sample["session_id"],
        "execution_id": sample["execution_id"],
        "cleanup_status": "completed" if discarded else "retained",
    }
    path = root / "cleanup.json"
    try:
        if passed and not discarded:
            state["cleanup_status"] = "pending"
            atomic_json(path, state)
            try:
                if not isinstance(review_id, str) or not review_id:
                    raise ValueError("Missing review ID")
                cli("drop", str(root / "stage"), "--reviewed", review_id)
                state["cleanup_status"] = "completed"
            except (OSError, subprocess.SubprocessError, ValueError) as error:
                state.update(cleanup_status="failed", cleanup_error=str(error))
        atomic_json(path, state)
    except OSError as error:
        state["cleanup_record_error"] = str(error)
    return {**sample, **state}


def recover_cleanup(records_dir):
    """Reconcile one published, successful attempt without executing its tools again."""
    root = Path(records_dir).resolve()
    pvisor = find_cli()

    def cli(*args):
        return subprocess.check_output([pvisor, *args], cwd=root / "workspace", text=True)

    try:
        with (root / "bundle.json").open() as saved:
            fcntl.flock(saved, fcntl.LOCK_EX | fcntl.LOCK_NB)
            bundle = json.load(saved)
            sample = json.loads((root / "sample.json").read_text())
            payload = (root / "workspace/task.json").read_bytes()
            task = json.loads(payload)
            task_sha256 = hashlib.sha256(payload).hexdigest()
            patch = (root / "workspace/candidate.patch").read_bytes()
            if hashlib.sha256(patch).hexdigest() != task["candidate_patch_sha256"]:
                raise ValueError("Candidate patch digest mismatch")
            result = json.loads((root / "feedback.json").read_text())
            request_id = result["request_id"]
            if not isinstance(request_id, str) or not request_id:
                raise ValueError("Missing request identity")
            steps = validated_steps(task, result, request_id, task_sha256)
            guest = ["/usr/local/bin/python3", "task.py", request_id]
            saved_run, review_id = validate_review(bundle, guest, root)
            expected = build_sample(root, task, request_id, task_sha256, saved_run, steps)
            # Python equality alone treats False, 0 and 0.0 as interchangeable.
            if json.dumps(sample, sort_keys=True) != json.dumps(expected, sort_keys=True):
                raise ValueError("Sample does not match the original task, execution and feedback")
            if any(s["exit_code"] != 0 or s["timed_out"] for s in steps):
                raise ValueError("Failed tools must retain their stage")
            status_file = root / "cleanup.json"
            if status_file.exists():
                status = json.loads(status_file.read_text())
                if any(
                    status[key] != sample[key]
                    for key in ("request_id", "session_id", "execution_id")
                ):
                    raise ValueError("Cleanup record belongs to a different execution")
            current = json.loads(cli("review", "--json", str(root / "stage")))
            current_run, current_id = validate_review(current, guest, root)
            if any(current_run[k] != saved_run[k] for k in ("run_id", "execution_id")):
                raise ValueError("Review identity changed")
            state = current["filesystem"]["state"]
            if state != "discarded" and (
                state != "staged" or not review_id or current_id != review_id
            ):
                raise ValueError("Stage or review changed; inspect manually")
            return cleanup(root, sample, review_id, cli, discarded=state == "discarded")
    except (OSError, subprocess.SubprocessError, ValueError, TypeError, KeyError) as error:
        raise ExecutionError(f"Cannot reconcile cleanup at {root}: {error}") from error


def execute(task, candidate_patch):
    """Publish an immutable sample and return it with separate cleanup status.

    Nonzero tool exits and tool timeouts are returned as observations. ExecutionError
    reports infrastructure/preparation failures; existing artifacts stay on disk.
    Never rerun a published sample to retry cleanup.
    """
    pvisor = find_cli()
    work = Path(os.environ.get("WORK_ROOT", EXAMPLE / ".work")).resolve()
    work.mkdir(parents=True, exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="task-", dir=work))
    workspace, stage = root / "workspace", root / "stage"
    workspace.mkdir()
    payload = json.dumps(task, indent=2).encode()
    task = json.loads(payload)
    request_id = secrets.token_hex(16)
    task_sha256 = hashlib.sha256(payload).hexdigest()
    (workspace / "task.json").write_bytes(payload)
    guest = ["/usr/local/bin/python3", "task.py", request_id]
    shutil.copy2(candidate_patch, workspace / "candidate.patch")
    shutil.copy2(EXAMPLE / "task.py", workspace / "task.py")
    print(f"Records: {root}", flush=True)

    def cli(*args):
        return subprocess.check_output([pvisor, *args], cwd=workspace, text=True)

    # ROOTFS is an optional offline override; normally pVisor prepares the OCI image.
    config = root / "run.toml"
    config.write_text(
        '[run]\nexecutor = "vm"\ntimeout_ms = 300000\nstdio = "capture"\n'
        '[vm]\ncpus = 1\n[overlaynet]\nmode = "off"\n'
    )
    command = [
        pvisor,
        "run",
        "--config",
        str(config),
        "--rootfs",
        os.environ.get("ROOTFS", f"image={task['image']}"),
        "--memory",
        "1GiB",
        "--stage",
        str(stage),
        "--mount",
        f"{workspace}:stage",
    ]
    if os.environ.get("IMAGE_STORE"):
        command += ["--image-store", str(Path(os.environ["IMAGE_STORE"]).resolve())]
    try:
        execution = subprocess.run(
            [*command, "--", *guest],
            cwd=workspace,
            check=False,
        )
    except OSError as error:
        raise ExecutionError(f"Cannot launch pVisor; files retained at {root}") from error
    if execution.returncode and not stage.exists():
        raise ExecutionError(
            f"pVisor run exited {execution.returncode} before creating a stage; "
            f"see CLI diagnostics above. Files retained at {root}"
        )
    # Retain the record even when the guest exits unsuccessfully.
    try:
        bundle = json.loads(cli("review", "--json", str(stage)))
    except (OSError, subprocess.SubprocessError, ValueError) as error:
        raise ExecutionError(
            f"Cannot read execution record after pVisor run exited {execution.returncode}; "
            f"see CLI diagnostics above. Files retained at {root}"
        ) from error
    try:
        (root / "bundle.json").write_text(json.dumps(bundle, indent=2))
    except OSError as error:
        raise ExecutionError(f"Cannot save execution record; files retained at {root}") from error
    if execution.returncode != 0:
        raise ExecutionError(f"VM or task preparation failed; records retained at {root}")
    run, review_id = validate_review(bundle, guest, root)
    try:
        raw = cli("inspect", "--files", str(stage), "--", "cat", "result.json")
        (root / "feedback.json").write_text(raw)
        steps = validated_steps(task, json.loads(raw), request_id, task_sha256)
    except (OSError, subprocess.CalledProcessError, ValueError, KeyError, TypeError) as error:
        raise ExecutionError(
            f"Cannot collect tool feedback: {error}; records retained at {root}"
        ) from error
    sample = build_sample(root, task, request_id, task_sha256, run, steps)
    with (root / "bundle.json").open() as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        try:
            atomic_json(root / "sample.json", sample)
        except OSError as error:
            raise ExecutionError(f"Cannot publish sample; records retained at {root}") from error
        return cleanup(root, sample, review_id, cli)
