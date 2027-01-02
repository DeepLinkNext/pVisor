"""Linux x86_64 KVM acceptance for the product root stage and independent workspace."""

import argparse
import fcntl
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
    (tree / ("界" * 83 + "xx")).write_bytes(b"lower")
    (tree / "rename-source").write_bytes(b"source")
    (tree / "sync-source").write_bytes(b"lower")
    data = bytes(range(251)) * 523
    (tree / "copy-original").write_bytes(data)
    (tree / "copy-target").write_bytes(data)
    shutil.copy2(guest, tree / "probe")
    (root / "context/Dockerfile").write_text('FROM scratch\nCOPY tree/ /\nENTRYPOINT ["/probe"]\n')
    (root / "repo").mkdir()
    (root / "repo/source").write_bytes(b"original")


def verify(root, upper, volume):
    assert (upper / ".wh.rename-source").is_file()
    assert (upper / (".wh." + "界" * 83 + "xx")).is_file()
    assert (upper / "dest/moved").stat().st_mtime_ns == 1700000001123456789
    assert (upper / "sync-source").read_bytes() == b"Upper"
    original = (root / "context/tree/copy-original").read_bytes()
    expected = bytearray(original)
    expected[65534:65538] = b"edit"
    assert (upper / "copy-target").read_bytes() == expected
    assert (upper / "large-write").read_bytes() == bytes([0x73]) * (1024 * 1024)
    assert (upper / "fault-write").read_bytes() == bytes([0x53]) * (20 * 1024) + b"!"
    assert (root / "context/tree/copy-target").read_bytes() == original
    assert not (upper / "detached-pressure").exists()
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


def pipeline(root, binary):
    shim = root / "barrier.so"
    subprocess.run(
        ["cc", "-shared", "-fPIC", Path(__file__).with_name("root_wal_barrier.c"), "-o", shim],
        check=True,
        timeout=30,
    )
    tree = root / "context/tree"
    (tree / "readonly").mkdir()
    for cpus, action in [
        (1, "release"),
        (4, "fail"),
        (1, "transfer"),
        (4, "stop"),
        (2, "kill"),
        (2, "late"),
        (2, "budget"),
        (2, "tail"),
    ]:
        stage, control = root / f"stage-{action}", root / f"control-{action}"
        stage.mkdir()
        control.mkdir()
        upper = stage / "upper"
        output = root / f"out-{action}"
        fault = root / "fail-append"
        env = dict(
            os.environ,
            LD_PRELOAD=str(shim),
            PVISOR_GUEST_KERNEL="rust-native",
            PVISOR_REQUIRE_ROOT_WAL="1",
            PVISOR_VM_FS_WORKERS="2",
            TEST_WAL_APPEND_FAULT=str(fault),
            TEST_WAL_STAGE=str(stage),
        )
        args = [
            binary,
            "--rootfs",
            tree,
            "--stage-workspace",
            stage,
            "--readonly",
            control,
            "--cpus",
            str(cpus),
            "--task-stdio",
            "--",
            "/probe",
            "wal-pipeline",
            action,
        ]
        with (
            output.open("w") as log,
            subprocess.Popen(
                args, env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=log
            ) as proc,
        ):

            def wait_for(phase, ready, timeout=10):
                deadline = time.monotonic() + timeout
                while not ready():
                    assert proc.poll() is None, output.read_text()
                    if time.monotonic() >= deadline:
                        raise TimeoutError(
                            f"WAL pipeline stalled: {action}, {cpus} vCPU, waiting for {phase}, "
                            f"published={(upper / 'wal-barrier').exists()}: {output.read_text()}"
                        )
                    time.sleep(0.005)

            try:
                entered = stage / "entered"
                wait_for("syncfs barrier", lambda: entered.exists() and entered.stat().st_size == 1)
                print(f"{action} barrier: {entered.read_text()}")
                assert (upper / "wal-barrier").read_bytes() == b"source"
                assert (upper / ".wh.rename-source").is_file()
                if action == "tail":
                    (stage / "release").touch()
                    wait_for("WAL_TAIL_READY", lambda: "WAL_TAIL_READY" in output.read_text())
                    assert (upper / "tail").stat().st_size == 2 << 20
                    fault.touch()
                    (control / "go").touch()
                    wait_for("WAL_TAIL_FAILED", lambda: "WAL_TAIL_FAILED" in output.read_text())
                    assert (upper / "tail").stat().st_size == 2 << 20
                    fault.unlink()
                    (control / "retry").touch()
                    assert proc.wait(timeout=30) == 0, output.read_text()
                    assert "WAL_PIPELINE_OK" in output.read_text()
                    assert (upper / "tail").read_bytes() == b"\x01" * (2 << 20) + b"last"
                    continue
                if action == "transfer":
                    fault.touch()
                (control / "go").touch()
                marker = "WAL_BACKPRESSURE" if action == "transfer" else "WAL_STAGED"
                if action in ("kill", "late"):
                    wait_for(
                        "WAL_RESUME",
                        lambda: "WAL_RESUME" in output.read_text(),
                        40 if action == "late" else 5,
                    )
                    assert not (upper / "later").exists()
                else:
                    wait_for(
                        marker,
                        lambda: marker in output.read_text(),
                        20 if action == "budget" else 10,
                    )
                assert not (upper / "budget").exists()
                assert not (upper / "append").exists()
                assert not (upper / "private-0").exists()
                assert not (upper / "backpressure").exists()
                assert "WAL_PIPELINE_OK" not in output.read_text()
                if action == "stop":
                    proc.kill()
                    proc.wait(timeout=5)
                    assert (upper / "wal-barrier").read_bytes() == b"source"
                    assert (upper / ".wh.rename-source").is_file()
                    assert not (upper / "append").exists()
                    print("stopped during barrier: prefix intact")
                    continue
                if action == "transfer":
                    fault.unlink()
                (stage / ("fail" if action in ("fail", "kill") else "release")).touch()
                assert proc.wait(timeout=30) == 0, output.read_text()
            finally:
                if proc.poll() is None:
                    (stage / "release").touch()
                    proc.kill()
        assert "WAL_PIPELINE_OK" in output.read_text()
        if action in ("kill", "late"):
            assert (upper / "later").read_bytes() == b"next"
            assert (upper / "wal-barrier").read_bytes() == b"source"
            print(f"resumed WAL after {action}")
            continue
        if action == "budget":
            assert (upper / "budget").read_bytes() == b"\x5a" * 65536
            continue
        if action == "transfer":
            accepted = int(output.read_text().split("WAL_BACKPRESSURE ")[1].split()[0])
            assert (upper / "backpressure").read_bytes() == b"\x5a" * accepted
            print(f"transfer failed: retry published {accepted} bytes")
            continue
        for index in range(2):
            assert (upper / f"private-{index}").read_bytes() == bytes([index + 1]) * (3 << 20)
        data = (upper / "append").read_bytes()
        records = [data[i : i + 4096] for i in range(0, len(data), 4096)]
        assert len(records) == 96
        for writer in range(2):
            own = [record for record in records if record[0] // 48 == writer]
            assert own == [bytes([writer * 48 + i]) * 4096 for i in range(48)]
        print(f"{cpus} vCPU, {action}: {output.read_text().strip()}")


def docker_env(root):
    return dict(
        os.environ, PVISOR_DOCKER_HOME=str(root / "store"), PVISOR_IMAGE_STORE=str(root / "images")
    )


def wait_for_teardown(instance):
    # The exit receipt can precede release of the owner and VM leases.
    deadline = time.monotonic() + 5
    for lock in ("owner.lock", "vm.lock"):
        with (instance / lock).open("rb") as lease:
            while True:
                try:
                    fcntl.flock(lease, fcntl.LOCK_SH | fcntl.LOCK_NB)
                    break
                except BlockingIOError:
                    if time.monotonic() >= deadline:
                        raise TimeoutError(f"container still holds {lock}") from None
                    time.sleep(0.01)


def wal_measurements(output):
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
    return wal_profiles


def docker(root, binary):
    def cli(*args, **overrides):
        result = subprocess.run(
            [binary, *args],
            env=dict(env, **overrides),
            cwd=root,
            timeout=90,
            # Guest stdout can split a multi-write profile record on stderr.
            capture_output=True,
            text=True,
        )
        print(result.stdout, result.stderr, sep="\n", flush=True)
        result.check_returncode()
        return result

    # The root and workspace cannot both own the WAL device.
    env = dict(docker_env(root), PVISOR_STAGE_BACKEND="native")
    with (root / "context/tree/copy-interrupt").open("wb") as stream:
        for index in range(48):
            stream.write(bytes([index]) * (1 << 20))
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
    assert "CHECKPOINT_OK" in output.stdout
    (instance,) = (root / "store/instances").iterdir()
    (volume,) = instance.glob("stages/*/*/upper")
    verify(root, instance / "upper", volume)
    wait_for_teardown(instance)
    bind = ("verify", "--mount", "/work")
    review = json.loads(cli("review", *bind, "--json").stdout)
    cli("drop", *bind, "--reviewed", review["review_context"]["review_id"])
    (root / "repo/restart").touch()
    assert "RESTART_OK" in cli("start", "-a", "verify").stdout
    assert (root / "repo/source").read_bytes() == b"original"
    assert not (root / "repo/volume-only").exists()
    identity = cli("run", "--name", "identity", "--network", "none", "wal:local", "wal-identity")
    assert "IDENTITY_OK" in identity.stdout
    assert "IDENTITY_OK" in cli("start", "-a", "identity").stdout
    # The first MiB above the x86 MMIO gap occupies the legacy WAL address.
    for ram in (3328, 3329, 4096, 6144):
        name = f"layout-{ram}"
        output = cli(
            "run",
            "--name",
            name,
            "--cpus",
            "1",
            "--memory",
            f"{ram}m",
            "--network",
            "none",
            "wal:local",
            "wal-layout",
            PVISOR_FS_PROFILE="1",
            PVISOR_REQUIRE_ROOT_WAL="1",
        )
        assert "LAYOUT_COMMIT_OK" in output.stdout, ram
        wal_measurements(output.stderr)
        assert "LAYOUT_RESTART_OK" in cli("start", "-a", name).stdout, ram
    for recover in (False, True):
        async_writeback(root, binary, env, recover)
    scratch = root / "memory"
    scratch.mkdir()
    assert (
        "MEMORY_BATCHES_OK"
        in cli(
            "run",
            "--rm",
            "--cpus",
            "2",
            "--memory",
            "256m",
            "--network",
            "none",
            "-v",
            f"{scratch}:/work:rw",
            "wal:local",
            "memory-batches",
        ).stdout
    )
    assert (scratch / "mapped").read_bytes() == b"i" * 4097 + bytes(8 * 1024 * 1024 - 4097)
    with (scratch / "stream").open("wb") as stream:
        for index in range(160):
            stream.write(bytes([index]) * (1 << 20))
    assert (
        "MOUNTED_CACHE_OK"
        in cli(
            "run",
            "--rm",
            "--cpus",
            "2",
            "--memory",
            "128m",
            "--network",
            "none",
            "-v",
            f"{scratch}:/work:rw",
            "wal:local",
            "mounted-cache",
        ).stdout
    )
    with (scratch / "stream").open("rb") as stream:
        for index in range(160):
            block = bytearray([index]) * (1 << 20)
            if index == 0:
                block[4096] = 0x59
            assert stream.read(len(block)) == block
        assert not stream.read(1)
    assert (
        "INTERRUPT_COPY_OK"
        in cli(
            "run",
            "--rm",
            "--cpus",
            "2",
            "--memory",
            "256m",
            "--network",
            "none",
            "wal:local",
            "interrupt-copy",
        ).stdout
    )
    assert (
        "PIPE_PRESSURE_OK"
        in cli(
            "run",
            "--rm",
            "--cpus",
            "2",
            "--memory",
            "128m",
            "--network",
            "none",
            "wal:local",
            "pipe-pressure",
        ).stdout
    )
    assert (
        "MEMORY_PRESSURE_OK"
        in cli(
            "run",
            "--rm",
            "--cpus",
            "2",
            "--memory",
            "128m",
            "--network",
            "none",
            "wal:local",
            "memory-pressure",
        ).stdout
    )
    quota = cli(
        "run",
        "--rm",
        "--cpus",
        "1",
        "--memory",
        "128m",
        "--network",
        "none",
        "wal:local",
        "wal-quota",
        PVISOR_FS_PROFILE="1",
    )
    assert "WAL_QUOTA_OK" in quota.stdout
    stats = wal_measurements(quota.stderr)
    released = max(m.get("wal_released_bytes", {}).get("units", 0) for m in stats)
    assert released > 256 * 1024 * 1024, f"only released {released} WAL bytes"
    assert all("wal_release_errors" not in m for m in stats)
    for ram, mib in ((256, 4), (256, 16), (128, 24), (256, 32), (256, 36), (256, 40)):
        output = cli(
            "run",
            "--rm",
            "--cpus",
            "1",
            "--memory",
            f"{ram}m",
            "--network",
            "none",
            "wal:local",
            f"wal-cache-{mib}m",
            PVISOR_FS_PROFILE="1",
        )
        assert f"WAL_CACHE_OK {mib}" in output.stdout
        wal_profiles = wal_measurements(output.stderr)
        reads = max(m.get("WAL_READ", {}).get("calls", 0) for m in wal_profiles)
        size = max(m.get("wal_read_bytes", {}).get("units", 0) for m in wal_profiles)
        print(f"{ram} MiB VM, {mib} MiB WAL cache probe: {reads} log reads, {size} bytes")
        if ram == 256 and mib <= 16:
            assert reads == 0
        elif mib == 32:
            # One full sequential scan in separate 4 KiB calls, beyond the clean budget.
            assert 0 < reads < mib * 256 // 2
            assert 0 < size <= (mib * 1024 * 1024 + 65536) * 9 // 8
        elif mib == 36:
            # The strided scan must not fetch neighboring pages on each miss.
            assert reads > 0
            assert size <= reads * 4096 + 65536 * 2
        elif mib == 40:
            # Two sequential scans must refault, but not once per 4 KiB frame.
            assert 0 < reads < mib * 256
            assert 0 < size <= (2 * mib * 1024 * 1024 + 65536) * 9 // 8
        else:
            assert reads > 0


def verify_wave(upper, seed, wave):
    folder = upper / "chaos"
    assert (upper / ".wh.rename-source").is_file()
    assert (folder / "moved").read_bytes() == b"source"
    for worker in range(4):
        size, block = 1024 * 1024, 4096

        def pattern(step):
            return bytes([(seed + wave * 19 + worker * 37 + step * 11) % 251])

        expected = bytearray(pattern(0) * size)
        state = seed ^ (wave << 32) ^ worker
        for step in range(1, 17):
            state = (state * 6364136223846793005 + 1) % (1 << 64)
            offset = (state >> 32) % (size - block)
            expected[offset : offset + block] = pattern(step) * block
            if step % 3 == 0:
                end = offset + block // 2
                expected[end:] = bytes(size - end)
        expected += bytes(block) + pattern(0) * block
        path = folder / f"w{wave}-{worker}"
        assert path.read_bytes() == expected, f"published bytes: seed {seed}, {path.name}"
        assert (folder / f"{path.name}-link").samefile(path)
        assert (folder / f"{path.name}-sym").readlink() == Path(path.name)
        assert not (folder / f"tmp-{worker}").exists()


def chaos(root, binary, seed, rounds, waves):
    env = dict(docker_env(root), PVISOR_GUEST_KERNEL="rust-native")
    tmp = root / "tmp"
    tmp.mkdir(mode=0o700)
    env["TMPDIR"] = str(tmp)

    def cli(*args, **kwargs):
        return subprocess.run([binary, *args], cwd=root, env=env, timeout=90, **kwargs)

    cli("build", "--network", "none", "-t", "wal:local", "context", check=True)
    instances = root / "store/instances"

    def instance_dirs():
        return {p for p in instances.glob("*") if p.name != ".retired"}

    for trial in range(rounds):
        case_seed = (seed + trial) % (1 << 64)
        name = f"chaos-{trial}"
        faults = {1 + case_seed % (waves - 1), waves - 1}
        stop = trial % 2 == 1
        cpus = "4" if trial % 4 >= 2 else "1"
        memory = "128m" if trial % 4 in (1, 2) else "256m"
        print(
            f"{name}: seed={case_seed} faults={sorted(faults)} {stop=} {cpus=} {memory=}",
            flush=True,
        )
        control = root / name
        control.mkdir()
        existing = instance_dirs()
        args = [
            binary,
            "run",
            "--name",
            name,
            "--cpus",
            cpus,
            "--memory",
            memory,
            "--network",
            "none",
            "-v",
            f"{control}:/work:rw",
            "wal:local",
            "wal-chaos",
            str(case_seed),
            str(waves),
        ]
        with subprocess.Popen(args, cwd=root, env=env) as proc:

            def wait_for(predicate):
                deadline = time.monotonic() + 45
                while not predicate():
                    assert proc.poll() is None, f"{name}: early guest exit {proc.returncode}"
                    if time.monotonic() >= deadline:
                        raise TimeoutError(f"{name}: waiting for guest or publication")
                    time.sleep(0.01)

            try:
                wait_for(lambda: instance_dirs() != existing)
                (instance,) = instance_dirs() - existing
                upper = instance / "upper"
                saved = instance / "saved-upper"
                for wave in range(waves):
                    print(f"{name}: wave {wave}", flush=True)
                    if wave in faults:
                        upper.rename(saved)
                        (control / f"retry-{wave}").touch()
                    (control / f"go-{wave}").touch()
                    wait_for((control / f"queued-{wave}").exists)
                    if wave in faults:
                        assert (saved / "chaos/checkpoint").read_text() == str(wave)
                        assert not (saved / f"chaos/w{wave}-0").exists()
                        assert not (saved / "chaos/unpublished").exists()
                        assert not (saved / "chaos/spool-pressure").exists()
                        verify_wave(saved, case_seed, wave - 1)
                        saved.rename(upper)
                        (control / f"restored-{wave}").touch()
                    checkpoint = upper / "chaos/checkpoint"
                    expected = str(wave + 1)
                    wait_for(lambda: checkpoint.exists() and checkpoint.read_text() == expected)
                    verify_wave(upper, case_seed, wave)
                    assert not (upper / "chaos/unpublished").exists()
                    assert not (upper / "chaos/spool-pressure").exists()
                tail = upper / "chaos/exit-tail"
                wait_for((control / "drain-ready").exists)
                assert not tail.exists()
                if stop:
                    cli("stop", "-t", "0", "-s", "KILL", name, check=True)
                    assert proc.wait(timeout=45) == 137, f"{name}: stop: {proc.returncode}"
                else:
                    (control / "finish").touch()
                    assert proc.wait(timeout=45) == 0, f"{name}: exit: {proc.returncode}"
                assert tail.read_text() == str(case_seed)
            finally:
                if proc.poll() is None:
                    try:
                        cli("stop", "-t", "0", name)
                        proc.wait(timeout=5)
                    finally:
                        if proc.poll() is None:
                            proc.kill()
        (control / "restart").write_text(str(waves))
        result = cli(
            "start", "-a", name, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True
        )
        print(result.stdout, end="", flush=True)
        result.check_returncode()
        assert f"WAL_CHAOS_RESTART_OK {waves}" in result.stdout
        for wave in range(waves):
            verify_wave(upper, case_seed, wave)
        cli("rm", name, check=True)
        assert instance_dirs() == existing
        assert not (instances / ".retired" / instance.name).exists()


def executor(root, binary):
    for size in range(252, 256):
        (root / "context/tree" / ("界" * 83 + "x" * (size - 249))).write_bytes(b"lower")
    tmp = root / "tmp"
    tmp.mkdir(mode=0o700)
    # Reserve the WAL device for the root; /work carries live checkpoint signals.
    env = dict(os.environ, TMPDIR=str(tmp), PVISOR_STAGE_BACKEND="native")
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
    parser.add_argument("entry", choices=["docker", "executor", "chaos", "pipeline"])
    parser.add_argument("binary", type=Path)
    parser.add_argument("guest", type=Path)
    parser.add_argument("--seed", type=int, default=266)
    parser.add_argument("--rounds", type=int, default=4)
    parser.add_argument("--waves", type=int, default=4)
    args = parser.parse_args()
    if not 0 <= args.seed < 2**64 or not 1 <= args.rounds <= 64 or not 2 <= args.waves <= 16:
        parser.error("require an unsigned 64-bit seed, 1–64 rounds and 2–16 waves")
    with tempfile.TemporaryDirectory(prefix="wal-root-") as directory:
        root = Path(directory)
        setup(root, args.guest)
        binary = args.binary.resolve()
        if args.entry == "pipeline":
            pipeline(root, binary)
        elif args.entry == "chaos":
            chaos(root, binary, args.seed, args.rounds, args.waves)
            print(
                f"chaos: {args.rounds} rounds of {args.waves} verified publications and restart passed"
            )
        else:
            {"docker": docker, "executor": executor}[args.entry](root, binary)
            print(f"{args.entry}: checkpoint, restart and stage isolation passed")
