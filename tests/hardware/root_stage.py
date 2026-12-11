"""Linux x86_64 KVM acceptance for the product root stage and independent workspace."""

import argparse
import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path


def setup(root, guest):
    tree = root / "context/tree"
    for sub in ("dev", "proc", "sys", "etc", "run", "tmp", "work", "deleted", "recreated", "wide"):
        (tree / sub).mkdir(parents=True)
    for sub in ("deleted", "recreated"):
        (tree / sub / "last").write_bytes(b"image")
    for number in range(300):
        (tree / "wide" / f"entry-{number:03}").write_text(str(number))
    data = bytes(range(251)) * 523
    (tree / "copy-original").write_bytes(data)
    (tree / "copy-target").write_bytes(data)
    shutil.copy2(guest, tree / "probe")
    (root / "context/Dockerfile").write_text('FROM scratch\nCOPY tree/ /\nENTRYPOINT ["/probe"]\n')
    (root / "repo").mkdir()
    (root / "repo/source").write_bytes(b"original")


def verify(root, upper, volume):
    original = (root / "context/tree/copy-original").read_bytes()
    expected = bytearray(original)
    expected[65534:65538] = b"edit"
    assert (upper / "copy-target").read_bytes() == expected
    assert (upper / "large-write").read_bytes() == bytes([0x73]) * (1024 * 1024)
    assert (upper / "fault-write").read_bytes() == bytes([0x53]) * (20 * 1024) + b"!"
    assert (root / "context/tree/copy-target").read_bytes() == original
    assert not (upper / "copy-original").exists()
    assert (upper / ".wh.deleted").is_file()
    assert (upper / "recreated/.wh..wh..opq").is_file()
    assert (upper / "recreated/new").read_bytes() == b"root only"
    assert not (upper / "deleted").exists()
    assert not (upper / "work/source").exists()
    assert not list(upper.rglob("volume-only"))
    assert sorted(p.name for p in volume.iterdir()) == ["source", "volume-only"]
    assert (volume / "source").read_bytes() == b"edited"
    assert (volume / "volume-only").read_bytes() == b"volume only"
    assert (root / "repo/source").read_bytes() == b"original"
    assert not (root / "repo/volume-only").exists()


def async_writeback(root, binary, env, recover):
    control = root / ("retry" if recover else "fail")
    control.mkdir()
    instances = root / "store/instances"
    existing = set(instances.iterdir())
    args = [
        binary,
        "run",
        "--name",
        control.name,
        "--cpus",
        "1",
        "--memory",
        "256m",
        "--network",
        "none",
        "-v",
        f"{control}:/work:rw",
        "wal:local",
        "async-writeback",
    ]
    with subprocess.Popen(args, cwd=root, env=env) as proc:

        def wait_for(predicate):
            deadline = time.monotonic() + 45
            while not predicate():
                assert proc.poll() is None, f"early guest exit {proc.returncode}"
                if time.monotonic() >= deadline:
                    raise TimeoutError("guest writeback handshake")
                time.sleep(0.01)

        try:
            wait_for(
                lambda: any(
                    (p / "upper/prior").exists() for p in set(instances.iterdir()) - existing
                )
            )
            (instance,) = set(instances.iterdir()) - existing
            upper = instance / "upper"
            saved = instance / "saved-upper"
            upper.rename(saved)
            (control / "unavailable").touch()
            wait_for(lambda: (control / "returned").exists())
            assert not (saved / "queued").exists()
            if recover:
                saved.rename(upper)
            (control / "exit").touch()
            assert proc.wait(timeout=45) == (0 if recover else 125)
            if recover:
                assert (upper / "queued").read_bytes() == b"queued"
                assert (upper / "final").read_bytes() == b"without explicit syncfs"
            else:
                assert (saved / "prior").read_bytes() == b"published"
                assert not (saved / "final").exists()
        finally:
            if proc.poll() is None:
                proc.kill()


def docker(root, binary):
    def cli(*args, **overrides):
        result = subprocess.run(
            [binary, *args],
            env=dict(env, **overrides),
            cwd=root,
            timeout=90,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        print(result.stdout, flush=True)
        result.check_returncode()
        return result.stdout

    env = dict(
        os.environ, PVISOR_DOCKER_HOME=str(root / "store"), PVISOR_IMAGE_STORE=str(root / "images")
    )
    cli("build", "--network", "none", "-t", "wal:local", "context")
    output = cli(
        "run",
        "--name",
        "verify",
        "--cpus",
        "1",
        "--memory",
        "256m",
        "--network",
        "none",
        "-v",
        f"{root}/repo:/work:stage",
        "wal:local",
    )
    assert "CHECKPOINT_OK" in output
    (instance,) = (root / "store/instances").iterdir()
    (volume,) = instance.glob("stages/*/*/upper")
    verify(root, instance / "upper", volume)
    cli("drop", "verify", "--mount", "/work")
    (root / "repo/restart").touch()
    assert "RESTART_OK" in cli("start", "-a", "verify")
    assert (root / "repo/source").read_bytes() == b"original"
    assert not (root / "repo/volume-only").exists()
    for recover in (False, True):
        async_writeback(root, binary, env, recover)
    for mib in (4, 16):
        output = cli(
            "run",
            "--rm",
            "--cpus",
            "1",
            "--memory",
            "256m",
            "--network",
            "none",
            "wal:local",
            f"wal-cache-{mib}m",
            PVISOR_FS_PROFILE="1",
        )
        assert f"WAL_CACHE_OK {mib}" in output
        profiles = [
            json.loads(line.removeprefix("pvisor-fs-profile "))
            for line in output.splitlines()
            if line.startswith("pvisor-fs-profile ")
        ]
        wal_profiles = [
            p["measurements"]
            for p in profiles
            if p["component"] == "virtio-fs-protocol" and "WAL_APPEND" in p["measurements"]
        ]
        assert wal_profiles and any("SYNCFS" in m for m in wal_profiles)
        reads = max(m.get("WAL_READ", {}).get("calls", 0) for m in wal_profiles)
        print(f"{mib} MiB WAL cache probe: {reads} log reads")
        assert (reads == 0) == (mib == 4), f"unexpected WAL reads for {mib} MiB: {reads}"


def executor(root, binary):
    tmp = root / "tmp"
    tmp.mkdir(mode=0o700)
    env = dict(os.environ, TMPDIR=str(tmp))
    (root / "repo/observe").touch()
    with subprocess.Popen([binary, root], env=env) as proc:
        try:
            deadline = time.monotonic() + 60
            while not (published := list(tmp.glob("pvisor-krun-*/root-stage/upper/recreated/new"))):
                assert proc.poll() is None, f"executor exited {proc.returncode} before checkpoint"
                if time.monotonic() >= deadline:
                    raise TimeoutError("executor did not publish its root stage")
                time.sleep(0.025)
            (new_file,) = published
            upper = new_file.parents[1]
            verify(root, upper, root / "first/upper")
            shutil.copytree(upper, root / "retained", symlinks=True)
            (root / "repo/observed").touch()
            assert proc.wait(timeout=45) == 0
        finally:
            if proc.poll() is None:
                proc.kill()
    (root / "repo/restart").touch()
    subprocess.run(
        [binary, root],
        check=True,
        timeout=90,
        env=dict(env, TEST_RETAINED_UPPER=str(root / "retained")),
    )
    assert not (root / "retained").exists()
    assert (root / "repo/source").read_bytes() == b"original"
    assert not (root / "repo/volume-only").exists()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("entry", choices=["docker", "executor"])
    parser.add_argument("binary", type=Path)
    parser.add_argument("guest", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="wal-root-") as directory:
        root = Path(directory)
        setup(root, args.guest)
        {"docker": docker, "executor": executor}[args.entry](root, args.binary.resolve())
        print(f"{args.entry}: checkpoint, restart and stage isolation passed")
