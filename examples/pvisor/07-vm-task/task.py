"""Guest-side preparation and execution of two recorded Agent tool calls."""

import ctypes
import hashlib
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path


def main():
    workspace = Path.cwd()
    payload = (workspace / "task.json").read_bytes()
    task = json.loads(payload)
    request_id = sys.argv[1]
    task_sha256 = hashlib.sha256(payload).hexdigest()
    patch = workspace / "candidate.patch"
    if hashlib.sha256(patch.read_bytes()).hexdigest() != task["candidate_patch_sha256"]:
        raise RuntimeError("Candidate patch digest mismatch")
    git = ["git", "-c", f"safe.directory={task['workdir']}", "-C", task["workdir"]]
    revision = subprocess.check_output([*git, "rev-parse", "HEAD"], text=True).strip()
    if revision != task["base_commit"]:
        subprocess.run([*git, "checkout", "--detach", task["base_commit"]], check=True)
    subprocess.run([*git, "apply", "--check", str(patch)], check=True)
    subprocess.run([*git, "apply", str(patch)], check=True)
    # OCI runtimes normally inject this file; an extracted rootfs may omit it.
    hosts = Path("/etc/hosts")
    content = hosts.read_text() if hosts.exists() else ""
    if not any("localhost" in line.split("#", 1)[0].split()[1:] for line in content.splitlines()):
        hosts.write_text(content.rstrip() + "\n127.0.0.1 localhost\n")
    run_steps(task, workspace, request_id, task_sha256)


def adopted_children():
    try:
        return [int(pid) for pid in Path("/proc/thread-self/children").read_text().split()]
    except FileNotFoundError:
        # Some guest kernels omit CONFIG_CHECKPOINT_RESTORE's children file.
        children = []
        for entry in Path("/proc").iterdir():
            if not entry.name.isdigit():
                continue
            try:
                fields = (entry / "stat").read_bytes().rsplit(b")", 1)[1].split()
            except (FileNotFoundError, ProcessLookupError, PermissionError):
                continue
            if int(fields[1]) == os.getpid():
                children.append(int(entry.name))
        return children


def reap_descendants():
    # Only the isolated helper owns these children. An unreaped child retains
    # its PID even if it exits between enumeration and signalling.
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        try:
            if os.waitpid(-1, os.WNOHANG)[0]:
                continue
        except ChildProcessError:
            return
        for pid in adopted_children():
            try:
                os.kill(pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
        time.sleep(0.01)
    raise TimeoutError("Tool descendants still running; stopping batch")


def supervise(request):
    # PR_SET_CHILD_SUBREAPER adopts double-forked jobs even after setsid().
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.prctl(36, 1, 0, 0, 0) != 0:
        err = ctypes.get_errno()
        raise OSError(err, os.strerror(err))
    signal.signal(signal.SIGCHLD, signal.SIG_DFL)
    # Inherited pipes must not keep a finished shell's output open forever.
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        process = subprocess.Popen(
            ["/bin/bash", "-c", request["command"]],
            env={**os.environ, **request["environment"]},
            cwd=request["workdir"],
            stdin=subprocess.DEVNULL,
            stdout=out,
            stderr=err,
            start_new_session=True,
        )
        try:
            code = process.wait(timeout=request["timeout"])
        except subprocess.TimeoutExpired:
            process.kill()
            process.wait(timeout=5)
            code = None
        finally:
            reap_descendants()
        out.seek(0)
        err.seek(0)
        return {
            "exit_code": code,
            "stdout": out.read().decode(errors="replace"),
            "stderr": err.read().decode(errors="replace"),
            "timed_out": code is None,
        }


def run_steps(task, workspace, request_id, task_sha256, *, timeout=180):
    steps = []
    for step in task["steps"]:
        request = {
            "command": step["command"],
            "environment": task.get("environment", {}),
            "workdir": task["workdir"],
            "timeout": timeout,
        }
        helper = subprocess.run(
            [sys.executable, "-I", __file__, "--supervise"],
            input=json.dumps(request).encode(),
            stdout=subprocess.PIPE,
            check=True,
            timeout=timeout + 15,
        )
        steps.append(
            {
                **{key: step[key] for key in ("step", "tool_call_id", "command") if key in step},
                **json.loads(helper.stdout),
            }
        )
        result = {"request_id": request_id, "task_sha256": task_sha256, "steps": steps}
        (workspace / "result.json").write_text(json.dumps(result, indent=2))
    # Tool failures are observations for the caller, not missing execution results.


if __name__ == "__main__":
    if sys.argv[1:] == ["--supervise"]:
        print(json.dumps(supervise(json.load(sys.stdin))))
    else:
        main()
