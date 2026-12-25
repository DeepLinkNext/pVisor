"""Guest-only helper shipped as Python source to exec. Never import host code."""

import base64
import ctypes
import hashlib
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
import zlib
from pathlib import Path


def digest(data):
    return hashlib.sha256(data).hexdigest()


def capture(stream):
    stream.seek(0)
    data = stream.read()
    return dict(size=len(data), sha256=digest(data), data=base64.b64encode(data).decode())


def become_subreaper():
    # Each guest helper runs exactly one command. Adopt its orphaned descendants.
    libc = ctypes.CDLL(None, use_errno=True)
    pr_set_child_subreaper = 36
    if libc.prctl(pr_set_child_subreaper, 1, 0, 0, 0) != 0:
        err = ctypes.get_errno()
        raise OSError(err, os.strerror(err))


def stop_command(proc):
    deadline = time.monotonic() + 10
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    proc.wait(timeout=10)

    # Nested timeout and browser processes can create new sessions or groups.
    # Reap each generation before looking for newly adopted children.
    while time.monotonic() < deadline:
        try:
            if os.waitpid(-1, os.WNOHANG)[0]:
                continue
        except ChildProcessError:
            return
        for entry in Path("/proc").iterdir():
            if not entry.name.isdigit():
                continue
            try:
                fields = (entry / "stat").read_bytes().rsplit(b")", 1)[1].split()
                if int(fields[1]) == os.getpid():
                    os.kill(int(entry.name), signal.SIGKILL)
            except (FileNotFoundError, ProcessLookupError):
                continue
        time.sleep(0.01)
    raise TimeoutError("command descendants are still running after cleanup")


def execute(command, env):
    become_subreaper()
    with tempfile.TemporaryFile() as out, tempfile.TemporaryFile() as err:
        start = time.monotonic()
        proc = subprocess.Popen(
            ["/bin/sh", "-c", command],
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=out,
            stderr=err,
            start_new_session=True,
        )
        timed_out = False
        try:
            proc.wait(timeout=180)
        except subprocess.TimeoutExpired:
            timed_out = True
            stop_command(proc)
        return dict(
            command=digest(command.encode()),
            seconds=time.monotonic() - start,
            rc=proc.returncode,
            timeout=timed_out,
            stdout=capture(out),
            stderr=capture(err),
        )


def run(req):
    env = req["env"]
    smoke = req["smoke"]
    if smoke:
        Path("/app").mkdir(exist_ok=True)
    os.chdir("/app")

    def git(*args, **overrides):
        return subprocess.check_output(
            ["git", *args], env={**env, **overrides}, stderr=subprocess.PIPE, timeout=240
        )

    if req["op"] == "init":
        if smoke and not Path(".git").exists():
            if any(Path(".").iterdir()):
                raise ValueError("the smoke image requires an empty /app or a clean repository")
            git("init", "-q", "-b", "main")
            timestamp = "2000-01-01T00:00:00Z"
            git(
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.org",
                "commit",
                "-qm",
                "seed",
                "--allow-empty",
                GIT_AUTHOR_DATE=timestamp,
                GIT_COMMITTER_DATE=timestamp,
            )
        head = git("rev-parse", "HEAD").decode().strip()
        if git("status", "--porcelain=v1", "--untracked-files=all"):
            raise ValueError("dirty initial checkout")
        cmdline = Path("/proc/cmdline").read_text() if req["vm"] else ""
        return dict(
            head=head,
            tree=git("write-tree").decode().strip(),
            env=digest(json.dumps(env, sort_keys=True).encode()),
            kernel=os.uname().release,
            wal="PVISOR_ROOT_WAL=1" in cmdline,
        )
    if req["op"] == "step":
        return execute(req["command"], env)

    # Include committed, staged and untracked changes without altering the real index.
    with tempfile.TemporaryDirectory() as tmp:
        index = dict(GIT_INDEX_FILE=tmp + "/index")
        git("read-tree", "HEAD", **index)
        git("add", "-A", "--", ".", **index)
        patch = git(
            "diff",
            "--cached",
            "--binary",
            "--full-index",
            "--no-textconv",
            "--no-ext-diff",
            req["head"],
            "--",
            ".",
            **index,
        )
        return dict(patch=digest(patch), size=len(patch))


if __name__ == "__main__":
    request = json.loads(base64.b64decode(sys.argv[1]))
    token = request["token"]
    try:
        result = run(request)
    except Exception as error:
        result = dict(error=str(error)[:512])
    result["token"] = token
    payload = base64.b64encode(zlib.compress(json.dumps(result).encode()))
    path = Path("/tmp/.replay-" + token)
    temp = path.with_suffix(".part-" + token)
    temp.write_bytes(payload)
    os.replace(temp, path)
    if request["previous"]:
        Path("/tmp/.replay-" + request["previous"]).unlink(missing_ok=True)
    print(str(len(payload)) + ":" + payload[:48000].decode())
