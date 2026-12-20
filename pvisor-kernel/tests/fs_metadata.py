"""Check Rust native metadata routes and bounded namespace stress on Linux KVM."""

import argparse
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

import stat_visibility
from stat_visibility import expect_counter, final_counter


def check_queue_handoff(vm, guest, output):
    # The host may not have two physical cores. Compare negotiation on the same runner.
    for mode, policy in ((None, "forced"), ("auto", "auto"), ("0", None)):
        expected = None
        for cpus, workers in ((1, 1), (4, 1), (4, 4)):
            log = output / f"handoff-{mode or 'default'}-{cpus}-{workers}.stderr.log"
            with tempfile.TemporaryDirectory(dir=output) as directory:
                root = Path(directory)
                (root / "etc").mkdir()
                (root / "etc/hosts").write_text("127.0.0.1 localhost\n::1 localhost\n")
                shutil.copy2(guest, root / "probe")
                settings = {"PVISOR_VM_FS_WORKERS": str(workers)}
                if mode is not None:
                    settings["PVISOR_VM_FS_QUEUE_HANDOFF"] = mode
                result = profiled_probe(vm, root, log, "--handoff", cpus=cpus, settings=settings)
                result.check_returncode()
                for i in range(cpus):
                    assert (root / f"writer-{i}").read_bytes() == bytes([i + 1]) * 4096
            profile = log.read_text()
            if cpus == 1 and policy is not None:
                counter = f"handoff_{policy}_queues"
                if final_counter(profile, "virtio-fs-dispatch", counter, "units"):
                    expected = policy
            for name in ("forced", "auto"):
                expect_counter(
                    profile,
                    "virtio-fs-dispatch",
                    f"handoff_{name}_queues",
                    name == expected,
                    "units",
                )
            if expected == "forced" and not any(
                final_counter(profile, "virtio-fs-dispatch", name, "units")
                for name in ("handoff_hit", "handoff_miss")
            ):
                raise RuntimeError(f"negotiated handoff but no worker polled: {log}")


def profiled_probe(binary, root, log, *args, stage=None, cpus=2, settings=None):
    env = {k: v for k, v in os.environ.items() if not k.startswith(("PVISOR_VM_", "PVISOR_FS_"))}
    env.update(PVISOR_GUEST_KERNEL="rust-native", PVISOR_FS_PROFILE="1")
    env.update(settings or {})
    if stage is not None:
        env["PVISOR_REQUIRE_ROOT_WAL"] = "1"
    command = [
        binary,
        "--rootfs",
        root,
        "--cpus",
        str(cpus),
        "--memory",
        "128",
        "--task-stdio",
        *(["--stage-workspace", stage] if stage is not None else []),
        "--",
        "/probe",
        *args,
    ]
    with log.open("wb") as err:
        return subprocess.run(
            command, input=b"", stdout=subprocess.PIPE, stderr=err, timeout=30, env=env
        )


def check_wal_scans(binary, guest, output):
    for count in (32, 512):
        with tempfile.TemporaryDirectory(dir=output) as directory:
            root = Path(directory) / "root"
            stage = Path(directory) / "stage"
            stage.mkdir()
            files = root / "files"
            files.mkdir(parents=True)
            for i in range(count):
                (files / f"f{i}").write_bytes(b"x")
            shutil.copy2(guest, root / "probe")
            log = output / f"wal-scan-{count}.stderr.log"
            result = profiled_probe(binary, root, log, "--wal-scan", str(count), stage=stage)
            if result.returncode != 0 or result.stdout != b"WAL_SCAN_OK\n":
                raise RuntimeError(f"WAL scan {count}: exit {result.returncode}; see {log}")
            profile = log.read_text()
            expect_counter(profile, "virtio-fs-protocol", "READINDEX", count == 512)
            attrs = stat_visibility.final_counter(profile, "virtio-fs-protocol", "GETATTR")
            # Allow mount and supervisor traffic, not a second request per file.
            if attrs > 24:
                raise RuntimeError(f"WAL scan {count}: {attrs} GETATTR calls; see {log}")


def check_statx_requests(binary, guest, output):
    counts = {}
    for method in ("fstatat", "statx", "force", "dont", "nested"):
        with tempfile.TemporaryDirectory(dir=output) as directory:
            root = Path(directory)
            files = root / "files"
            files.mkdir()
            if method == "nested":
                files /= "nested"
                files.mkdir()
            for i in range(512):
                file = files / f"f{i}"
                file.write_bytes(b"x" * (i % 7))
                file.chmod(0o644)
            shutil.copy2(guest, root / "probe")
            log = output / f"scan-{method}.stderr.log"
            result = profiled_probe(binary, root, log, "--scan", method)
            if result.returncode != 0 or result.stdout != b"SCAN_OK\n":
                raise RuntimeError(f"scan-{method}: exit {result.returncode}; see {log}")
            profile = log.read_text()
            counts[method] = tuple(
                stat_visibility.final_counter(profile, "virtio-fs-protocol", op)
                for op in ("LOOKUP", "GETATTR")
            )
    lookups, attrs = counts["fstatat"]
    for method, (lookup, getattr_) in counts.items():
        # At zero TTL the explicit sync modes still fetch attributes after the walk.
        extra = 512 if method in ("force", "dont") else 0
        extra_lookup = 512 if method == "nested" else 0
        if (
            lookup < 512
            or abs(lookup - lookups - extra_lookup) > 8
            or abs(getattr_ - attrs - extra) > 8
        ):
            raise RuntimeError(f"unexpected metadata scan counts (LOOKUP, GETATTR): {counts}")
    print(f"PASS: metadata scans (LOOKUP, GETATTR): {counts}", flush=True)


def check_exclusive_create(binary, guest, output):
    with tempfile.TemporaryDirectory(dir=output) as directory:
        root = Path(directory)
        shutil.copy2(guest, root / "probe")
        log = output / "exclusive-create.stderr.log"
        result = profiled_probe(binary, root, log, "--exclusive-create")
        if result.returncode != 0 or result.stdout != b"EXCLUSIVE_CREATE_OK\n":
            raise RuntimeError(f"exclusive create: exit {result.returncode}; see {log}")
        profile = log.read_text()
        creates = stat_visibility.final_counter(profile, "virtio-fs-protocol", "CREATE")
        mknods = stat_visibility.final_counter(profile, "virtio-fs-protocol", "MKNOD")
        if creates != 32 or mknods != 0:
            raise RuntimeError(f"expected 32 CREATE and no MKNOD, got {creates}/{mknods}")
        for i in range(32):
            path = root / f"exclusive-{i}"
            if path.read_bytes() != b"new" or path.stat().st_mode & 0o777 != 0o640:
                raise RuntimeError(f"wrong file contents or mode: {path}")


def check_open_metadata(binary, guest, output):
    counts = {}
    for mode in ("readonly", "direct", "truncate"):
        with tempfile.TemporaryDirectory(dir=output) as directory:
            root = Path(directory)
            files = root / "files"
            files.mkdir()
            for i in range(128):
                (files / f"f{i}").write_bytes(b"old")
            shutil.copy2(guest, root / "probe")
            log = output / f"open-{mode}.stderr.log"
            result = profiled_probe(binary, root, log, "--open-metadata", mode)
            if result.returncode != 0 or result.stdout != b"OPEN_METADATA_OK\n":
                raise RuntimeError(f"open {mode}: exit {result.returncode}; see {log}")
            profile = log.read_text()
            counts[mode] = {
                op: stat_visibility.final_counter(profile, "virtio-fs-protocol", op)
                for op in ("LOOKUP", "GETATTR", "OPEN", "SETATTR")
            }
            expected = b"" if mode == "truncate" else b"old"
            if any((files / f"f{i}").read_bytes() != expected for i in range(128)):
                raise RuntimeError(f"open {mode}: unexpected host content")
    read, direct, truncate = (counts[mode] for mode in ("readonly", "direct", "truncate"))
    if (
        direct["GETATTR"] - read["GETATTR"] != 128
        or direct["SETATTR"] != read["SETATTR"]
        or truncate["SETATTR"] - read["SETATTR"] != 128
        or read["LOOKUP"] != truncate["LOOKUP"]
        or read["LOOKUP"] != direct["LOOKUP"]
        or read["OPEN"] != truncate["OPEN"]
        or read["OPEN"] != direct["OPEN"]
    ):
        raise RuntimeError(f"unexpected open request counts: {counts}")
    print(f"PASS: open metadata counts: {counts}", flush=True)
    with tempfile.TemporaryDirectory(dir=output) as directory:
        root = Path(directory)
        (root / "subject").write_bytes(b"old")
        (root / "link").symlink_to("subject")
        shutil.copy2(guest, root / "probe")
        log = output / "open-visibility.stderr.log"
        result = profiled_probe(binary, root, log, "--open-visibility")
        if result.returncode != 0 or result.stdout != b"OPEN_VISIBILITY_OK\n":
            raise RuntimeError(f"open visibility: exit {result.returncode}; see {log}")


def check_remove_metadata(binary, guest, output):
    with tempfile.TemporaryDirectory(dir=output) as directory:
        root = Path(directory)
        for name, mode in (("removable", 0o755), ("protected", 0o555)):
            parent = root / name
            (parent / "dir").mkdir(parents=True)
            (parent / "file").write_bytes(b"keep")
            parent.chmod(mode)
        shutil.copy2(guest, root / "probe")
        log = output / "remove-metadata.stderr.log"
        result = profiled_probe(binary, root, log, "--remove-metadata")
        if result.returncode != 0 or result.stdout != b"REMOVE_METADATA_OK\n":
            raise RuntimeError(f"remove metadata: exit {result.returncode}; see {log}")
        if (
            any((root / "removable").iterdir())
            or (root / "protected/file").read_bytes() != b"keep"
            or not (root / "protected/dir").is_dir()
        ):
            raise RuntimeError("remove metadata: unexpected host namespace")


def run_wide(binary, guest, output, count):
    with tempfile.TemporaryDirectory(dir=output) as directory:
        root = Path(directory)
        wide = root / "wide"
        wide.mkdir()
        (wide / "mount").mkdir()
        (wide / "watched").touch()
        (wide / "held").write_bytes(b"old")
        (wide / "held").chmod(0o644)
        for i in range(count):
            file = wide / f"file{i}"
            file.touch()
            file.chmod(0o644)
        shutil.copy2(guest, root / "probe")
        log = output / f"wide-{count}.stderr.log"
        result = profiled_probe(binary, root, log, "--wide-dir", str(count))
        fields = result.stdout.split()
        if (
            result.returncode != 7
            or len(fields) != 3
            or fields[:2] != [b"WIDE_STAT_OK", str(count).encode()]
            or int(fields[2]) <= 0
            or (wide / "absent0").read_bytes() != b"old"
        ):
            raise RuntimeError(f"wide-{count}: exit {result.returncode}; see {log}")
        return stat_visibility.final_counter(log.read_text(), "virtio-fs-protocol", "LOOKUP")


def run_staged(binary, guest, output, enabled, seed=None):
    with tempfile.TemporaryDirectory(dir=output) as directory:
        root = Path(directory)
        lower = root / "lower"
        state = root / "state"
        lower.mkdir()
        state.mkdir()
        env = {
            key: value
            for key, value in os.environ.items()
            if not key.startswith(("PVISOR_VM_", "PVISOR_FS_"))
        } | {
            "TMPDIR": str(state),
            "PVISOR_GUEST_KERNEL": "rust-native",
            "PVISOR_VM_FS_WORKERS": "1" if seed is None else "2",
            "PVISOR_FS_PROFILE": "1",
        }
        label = "staged-default" if enabled else "staged-disabled"
        env.pop("PVISOR_TEST_FS_DEVICE", None)
        if not enabled:
            env["PVISOR_TEST_FS_DEVICE"] = "no-readindex"
        command = [binary, lower, "-", guest, "rust-readindex"]
        expected = b"RUST_READINDEX_OK\n"
        if seed is not None:
            label += f"-seed-{seed}"
            command.append(str(seed))
            expected = f"RUST_READINDEX_STRESS_OK seed={seed}\n".encode() + expected
        print(label, flush=True)
        stdout = output / f"{label}.stdout.log"
        stderr = output / f"{label}.stderr.log"
        with stdout.open("wb") as out, stderr.open("wb") as err:
            result = subprocess.run(command, input=b"", stdout=out, stderr=err, env=env, timeout=35)
        if result.returncode != 0 or stdout.read_bytes() != expected:
            raise RuntimeError(f"{label}: exit {result.returncode}; see {stdout} and {stderr}")
        profile = stderr.read_text(errors="replace")
        expect_counter(profile, "virtio-fs-protocol", "READINDEX", enabled)
        expect_counter(profile, "virtio-fs-dispatch", "vcpu_inline_metadata", False, "units")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("vm-api", "stat-guest", "metadata-case", "metadata-guest", "output"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    parser.add_argument("--seed", action="append", type=int, default=[])
    args = parser.parse_args()
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=False)

    # One positive and one negative lookup per extra name; allow for bootstrap traffic.
    vm = args.vm_api.resolve(strict=True)
    stat = args.stat_guest.resolve(strict=True)
    check_wal_scans(vm, stat, output)
    check_statx_requests(vm, stat, output)
    check_exclusive_create(vm, stat, output)
    check_open_metadata(vm, stat, output)
    check_remove_metadata(vm, stat, output)
    small, large = (run_wide(vm, stat, output, n) for n in (1024, 4096))
    expected = 2 * (4096 - 1024)
    if abs((large - small) - expected) > 32:
        raise RuntimeError(f"unrelated LOOKUPs during directory insertion: {small} -> {large}")
    print(f"PASS: wide-directory LOOKUPs {small} -> {large}", flush=True)

    for cpus, workers, inline, label in (
        (1, 1, None, "inline-default"),
        (1, 1, 0, "inline-disabled"),
        (1, 4, None, "inline-multiqueue"),
        (4, 4, None, "smp-multiqueue"),
        (4, 4, 0, "smp-multiqueue-disabled"),
    ):
        profile = stat_visibility.run(
            vm,
            stat,
            inline,
            output / f"{label}.stderr.log",
            workers=workers,
            cpus=cpus,
            backing_dir=output,
        )
        enabled = inline is None
        expect_counter(profile, "virtio-fs-dispatch", "vcpu_inline_metadata", enabled, "units")
        expect_counter(profile, "virtio-fs-dispatch", "vcpu_inline_lookup", enabled, "units")
        expect_counter(profile, "virtio-fs-protocol", "READINDEX", False)

    check_queue_handoff(vm, stat, output)
    case = args.metadata_case.resolve(strict=True)
    guest = args.metadata_guest.resolve(strict=True)
    run_staged(case, guest, output, enabled=True)
    run_staged(case, guest, output, enabled=False)
    for seed in args.seed:
        run_staged(case, guest, output, enabled=True, seed=seed)


if __name__ == "__main__":
    main()
