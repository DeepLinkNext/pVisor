"""Run one trusted command trace in isolated Docker and pVisor instances."""

import base64
import json
import os
import re
import shutil
import subprocess
import tempfile
import time
import uuid
import zlib
from pathlib import Path

from .dataset import HERE, encode, sha

ARMS = ("docker", "linux", "rngk")
GUEST = (HERE / "guest.py").read_text()
READ = """import sys
with open('/tmp/.replay-' + sys.argv[1], 'rb') as f:
    print(str(f.seek(0, 2)) + ':', end='')
    f.seek(int(sys.argv[2]))
    print(f.read(48000).decode())
"""


def invoke(args, env, seconds):
    try:
        result = subprocess.run(
            args, env=env, stdin=subprocess.DEVNULL, capture_output=True, timeout=seconds
        )
    except subprocess.TimeoutExpired:
        raise RuntimeError(f"{args[0]} {args[1]} timed out") from None
    if result.returncode:
        raise RuntimeError(
            f"{args[0]} {args[1]} failed: {result.stderr.decode(errors='replace')[-400:]}"
        )
    return result.stdout.strip()


def images(image, local, meta):
    if image.startswith("-") or (local and local.startswith("-")):
        raise ValueError("invalid image name")
    if not local:
        invoke(["docker", "pull", "--platform=linux/amd64", image], None, 900)
    info = json.loads(invoke(["docker", "image", "inspect", local or image], None, 60))[0]
    if info["Os"] != "linux" or info["Architecture"] != "amd64":
        raise ValueError("requires a linux/amd64 image")
    refs = info.get("RepoDigests") or []
    if "@" not in image:
        if local or not refs:
            raise ValueError("provide a digest-pinned image")
        image = refs[0]
    digest = image.rsplit("@", 1)[1]
    known = {info["Id"], info.get("Descriptor", {}).get("digest")}
    known.update(r.rsplit("@", 1)[-1] for r in refs)
    if not re.fullmatch("sha256:[0-9a-f]{64}", digest) or digest not in known:
        raise ValueError("Docker and pVisor image digests differ")
    if meta.get("manifest", digest) != digest:
        raise ValueError("unexpected trace image")
    return image, info["Id"]


def receive(execute, request):
    """Recover only the existing receipt after a lost reply. Never rerun a command."""
    token = request["token"]
    payload = base64.b64encode(encode(request)).decode()
    data = bytearray()
    expected = None
    try:
        first = execute(["-c", GUEST, payload], 300 if request["op"] == "step" else 900)
    except (RuntimeError, subprocess.TimeoutExpired):
        first = None
    while expected is None or len(data) < expected:
        if first is None:
            for attempt in range(4):
                try:
                    first = execute(["-c", READ, token, str(len(data))], 15)
                    break
                except (RuntimeError, subprocess.TimeoutExpired):
                    if attempt == 3:
                        raise RuntimeError("receipt unavailable") from None
                    time.sleep(1)
        size, _, piece = first.partition(b":")
        if not piece or not size.isdigit() or (expected is not None and int(size) != expected):
            raise ValueError("invalid receipt frame")
        expected = int(size)
        if expected > 128 * 1024 * 1024:
            raise ValueError("receipt exceeds 128 MiB")
        data.extend(piece)
        first = None
    if len(data) != expected:
        raise ValueError("receipt length changed")
    receipt = json.loads(zlib.decompress(base64.b64decode(data, validate=True)))
    if receipt.pop("token") != token:
        raise ValueError("wrong receipt")
    if "error" in receipt:
        raise RuntimeError(receipt["error"])
    return receipt


def trial(arm, image, docker_id, meta, steps, env, dest, pvisor, runtime):
    dest.mkdir()
    vm = arm != "docker"
    name = "agent-replay-" + uuid.uuid4().hex
    host = os.environ.copy()
    if vm:
        host.update(
            PVISOR_DOCKER_HOME=str(runtime / "home"),
            PVISOR_GUEST_KERNEL="rust-native" if arm == "rngk" else "linux",
            PVISOR_OCI_EPHEMERAL="1",
        )
        host.pop("PVISOR_REQUIRE_ROOT_WAL", None)
        host.pop("PVISOR_WAL_SYNC", None)
        if arm == "rngk":
            host.update(PVISOR_REQUIRE_ROOT_WAL="1", PVISOR_WAL_SYNC="tree")

    def cli(args, seconds=120):
        return invoke([pvisor if vm else "docker", *args], host, seconds)

    def execute(args, seconds):
        return cli(
            [
                "exec",
                "--workdir",
                "/",
                "--user",
                "0",
                name,
                "/usr/bin/env",
                "python3",
                "-I",
                "-B",
                *args,
            ],
            seconds,
        )

    previous = None

    def call(op, **kwargs):
        nonlocal previous
        token = uuid.uuid4().hex
        request = dict(
            token=token,
            previous=previous,
            op=op,
            vm=vm,
            env=env,
            smoke="manifest" not in meta,
            **kwargs,
        )
        result = receive(execute, request)
        previous = token
        return result

    row = dict(
        backend=arm,
        image=image,
        trace=meta["id"],
        commands=meta["commands_sha256"],
        expected=len(steps),
        timeout_s=180,
        steps=[],
        complete=False,
        removed=False,
    )

    def save():
        path = dest / "row.tmp"
        path.write_bytes(encode(row))
        path.replace(dest / "row.json")

    args = ["run", "-d", "--name", name, "--network", "none", "--cpus", "2", "--memory", "8g"]
    if not vm:
        args.extend(
            [
                "--pull=never",
                "--memory-swap",
                "8g",
                "--pids-limit",
                "2048",
                "--security-opt",
                "no-new-privileges",
            ]
        )
    try:
        cli(
            [
                *args,
                "--entrypoint",
                "/usr/bin/env",
                image if vm else docker_id,
                "python3",
                "-I",
                "-c",
                "import signal; signal.pause()",
            ],
            900,
        )
        initial = row["initial"] = call("init")
        if initial["wal"] != (arm == "rngk") or not initial["head"].startswith(
            meta.get("base", "")
        ):
            raise ValueError("unexpected kernel mode or initial commit")
        for step in steps:
            item = call("step", command=step["command"])
            if item["command"] != step["sha256"]:
                raise ValueError("command mismatch")
            for key in ("stdout", "stderr"):
                output = item[key]
                data = base64.b64decode(output.pop("data"), validate=True)
                if len(data) != output["size"] or sha(data) != output["sha256"]:
                    raise ValueError("output mismatch")
                (dest / f"{step['step']:03}.{key}").write_bytes(data)
            row["steps"].append(item)
            save()
        row["final"] = call("final", head=initial["head"])
        row["complete"] = True
    finally:
        try:
            cli(["rm", "-f", name], 240)
        except Exception:
            print(f"Check cleanup for {arm} instance {name} in {runtime}")
            if row["complete"]:
                raise
        else:
            row["removed"] = True
            shutil.rmtree(runtime)
        finally:
            save()
    return row


def run(args, meta, steps, env):
    if not steps:
        raise ValueError("an empty trace cannot be accepted")
    image, docker_id = images(args.image, args.docker_image, meta)
    env.update(
        HOME="/root",
        USER="root",
        LOGNAME="root",
        PWD="/app",
        GIT_CONFIG_COUNT="1",
        GIT_CONFIG_KEY_0="safe.directory",
        GIT_CONFIG_VALUE_0="/app",
    )
    args.out.mkdir(mode=0o700, parents=True)
    for arm in ARMS:
        print(arm, meta["id"], image, flush=True)
        runtime = Path(tempfile.mkdtemp(prefix="replay-"))
        trial(arm, image, docker_id, meta, steps, env, args.out / arm, args.pvisor, runtime)
