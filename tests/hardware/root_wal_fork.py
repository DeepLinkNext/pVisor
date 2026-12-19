"""Verify shared WAL history and private appends during Rust native OCI live fork."""

import argparse
import fcntl
import hashlib
import json
import os
import re
import shutil
import socket
import stat
import struct
import subprocess
import tempfile
import time
import uuid
from pathlib import Path


def mappings(binary, root, count, phase):
    rows = []
    indexes = set()
    base = next((root / "store/instances").glob("*/work/branch-wal/window"), None)
    expected = base.stat() if base else None
    checkpoint = base.with_name("checkpoint").stat() if base else None
    for proc in Path("/proc").glob("[0-9]*"):
        try:
            if (proc / "exe").resolve() != binary:
                continue
            if os.fsencode(root) not in (proc / "environ").read_bytes():
                continue
            lines = (proc / "maps").read_text().splitlines()
        except OSError:
            continue
        ram = {line.split()[4] for line in lines if "memfd:pvisor-live-fork" in line}
        wal = {line.split()[4] for line in lines if "memfd:pvisor-wal" in line}
        if not wal:
            continue
        assert len(wal) == 1, (proc, wal)
        (index,) = (line.split(None, 5) for line in lines if "/guest-index-" in line)
        region, flags, offset, device, inode, path = index
        start, end = (int(addr, 16) for addr in region.split("-"))
        assert flags.endswith("p") and int(offset, 16) == 0 and end > start, index
        info = Path(path).stat()
        assert info.st_ino == int(inode) and not info.st_mode & 0o222, index
        indexes.add((device, inode, end - start))
        private = {}
        history_open = False
        checkpoint_open = False
        for fd in (proc / "fd").iterdir():
            try:
                stat = fd.stat()
                if str(stat.st_ino) in wal and "memfd:pvisor-wal" in os.readlink(fd):
                    private[stat.st_ino] = stat.st_blocks * 512
                if expected and (
                    os.path.samestat(stat, expected) or os.path.samestat(stat, checkpoint)
                ):
                    info = (proc / "fdinfo" / fd.name).read_text().splitlines()
                    flags = next(line.split()[1] for line in info if line.startswith("flags:"))
                    assert int(flags, 8) & os.O_ACCMODE == os.O_RDONLY
                    history_open |= os.path.samestat(stat, expected)
                    checkpoint_open |= os.path.samestat(stat, checkpoint)
            except FileNotFoundError:
                continue
        if phase != "source":
            assert history_open, proc
        if phase in ("ready", "append"):
            assert checkpoint_open, proc
        assert len(private) == 1, private
        rows.append((ram, *private.popitem()))
    assert len(rows) == count, rows
    assert len({inode for _, inode, _ in rows}) == count, rows
    if phase in ("ready", "append"):
        assert all(len(ram) == 1 for ram, _, _ in rows), rows
        assert len(set.union(*(ram for ram, _, _ in rows))) == 1, rows
    assert len(indexes) == 1, indexes
    return sum(size for _, _, size in rows), indexes.pop()


def verify_restore_profile(root, count):
    restored = set()
    unpacked = []
    copied = set()
    for log in (root / "store/instances").glob("*/*.log"):
        for line in log.read_text(errors="replace").splitlines():
            if "pvisor-startup-profile " not in line:
                continue
            record = json.loads(line.split("pvisor-startup-profile ", 1)[1])
            if record["stage"] == "root_wal.restore_replay":
                assert record["bytes"] == 0 and record["outcome"] == "ok", record
                restored.add(record["pid"])
            elif record["stage"] == "kernel_unpack":
                assert record["outcome"] == "ok" and record["bytes"] > 0, record
                unpacked.append(record["pid"])
            elif record["stage"] == "kernel_owner_copy":
                copied.add(record["pid"])
    assert len(restored) == count, restored
    # Only the cold source should unpack a kernel, even across repeated forks.
    assert restored.isdisjoint(unpacked), (restored, unpacked)
    assert restored.isdisjoint(copied), (restored, copied)
    assert len(unpacked) == 1, unpacked
    print(f"restores={count} replay_bytes=0 source_unpacks=1 restore_unpacks=0 restore_copies=0")


def shared_file(root, count, name):
    files = list((root / "store/instances").glob(f"*/work/branch-wal/{name}"))
    assert len(files) == count, files
    stats = [file.stat() for file in files]
    assert len({(s.st_dev, s.st_ino) for s in stats}) == 1
    assert all(not s.st_mode & 0o222 for s in stats)
    if name == "window":
        assert stats[0].st_size > 26 << 20
    else:
        assert 0 < stats[0].st_size < 1 << 20
    return stats[0].st_blocks * 512, hashlib.sha256(files[0].read_bytes()).digest()


def physical_blocks(path):
    """Map fully populated, 4 KiB aligned test files via Linux x86-64 FIEMAP."""
    header = struct.Struct("=QQIIII")
    extent = struct.Struct("=QQQ16xI12x")
    block = 4096
    capacity = 128
    buf = bytearray(header.size + capacity * extent.size)
    locations = []
    with path.open("rb") as file:
        length = os.fstat(file.fileno()).st_size
        assert length and length % block == 0
        while len(locations) * block < length:
            start = len(locations) * block
            header.pack_into(buf, 0, start, length - start, 1, 0, capacity, 0)  # FIEMAP_FLAG_SYNC
            fcntl.ioctl(file, 0xC020660B, buf)  # FS_IOC_FIEMAP
            mapped = header.unpack_from(buf)[3]
            assert 0 < mapped <= capacity, path
            for i in range(mapped):
                logical, physical, size, flags = extent.unpack_from(
                    buf, header.size + i * extent.size
                )
                assert flags & ~0x2001 == 0, (path, flags)  # SHARED or LAST
                assert logical == len(locations) * block and physical and size > 0
                assert not (physical % block or size % block)
                locations.extend(range(physical, physical + min(size, length - logical), block))
    return locations


def verify_copy_up(root, size, count, strategy):
    instances = root / "store/instances"
    pin = next(p for p in instances.glob("*/work/branch-wal/objects/*") if p.stat().st_size == size)
    original = physical_blocks(pin)
    unique = set(original)
    private = []
    for path in instances.glob("*/upper/seed"):
        assert path.stat().st_dev == pin.stat().st_dev
        current = physical_blocks(path)
        assert len(current) == len(original) and current[0] not in unique
        changed = sum(a != b for a, b in zip(original, current))
        if strategy == "reflink":
            assert 0 < changed < len(original), changed
        else:
            assert set(current).isdisjoint(unique)
        unique.update(current)
        private.append(changed)
    assert len(private) == count
    print(
        f"copy_up={strategy} blocks_per_seed={len(original)} "
        f"private_4k_blocks={private} unique_seed_bytes={len(unique) * 4096}"
    )
    return len(unique) * 4096


class PressureChild:
    """Act as the sole cooperative scheduler inside an isolated hardware test."""

    def __init__(self, instances, cid, leaf):
        assert re.fullmatch("[a-f0-9]{64}", cid)
        (marker,) = (instances / cid).glob("ready-*")
        generation = marker.name.removeprefix("ready-")
        assert re.fullmatch("[a-f0-9]{32}", generation)
        self.target = {"container_id": cid, "generation": generation}
        self.leaf = leaf
        self.path = Path(f"/tmp/pvisor-host-{os.getuid()}/docker-{generation}.sock")
        self.identity = self.path.lstat()
        assert stat.S_ISSOCK(self.identity.st_mode)
        assert self.identity.st_uid == os.getuid() and stat.S_IMODE(self.identity.st_mode) == 0o600
        self.pid = self.call("status", "running")

    def call(self, operation, expected):
        command = {"operation": operation}
        if operation == "offload":
            command["file"] = None
        request = {
            "version": 1,
            "request_id": str(uuid.uuid4()),
            "target": self.target,
            "command": command,
        }
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
            stream.settimeout(45)
            stream.connect(str(self.path))
            peer = stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12)
            pid, uid, _ = struct.unpack("3i", peer)
            assert uid == os.getuid() and os.path.samestat(self.identity, self.path.lstat())
            assert str(pid) in (self.leaf / "cgroup.procs").read_text().split()
            stream.sendall(json.dumps(request).encode() + b"\n")
            with stream.makefile("rb") as reader:
                raw = reader.readline(65537)
        assert len(raw) <= 65536 and raw.endswith(b"\n")
        reply = json.loads(raw)
        assert all(reply[k] == request[k] for k in ("version", "request_id", "target"))
        result = reply["result"]
        assert "Ok" in result and result["Ok"]["state"] == expected, result
        if operation == "offload":
            report = result["Ok"]["memory"]
            assert report["backed_bytes"] > 0, report
            before = report["resident_before_bytes"]
            after = report["resident_after_bytes"]
            assert before > after >= 0, report
            print(f"OFFLOAD {self.leaf.name} before={before} after={after}")
        return pid


def verify_pool(owners):
    """Require distinct VMMs to map a common physical pool slot."""
    deadline = time.monotonic() + 175
    while time.monotonic() < deadline:
        seen = set()
        for owner in owners.values():
            slots = set()
            for line in Path(f"/proc/{owner.pid}/maps").read_text().splitlines():
                if "memfd:pvisor-shared-ram" not in line:
                    continue
                span, flags, offset, dev, inode, _ = line.split(None, 5)
                assert flags.endswith("p"), line
                start, end = (int(value, 16) for value in span.split("-"))
                for delta in range(0, end - start, 4096):
                    slots.add((dev, inode, int(offset, 16) + delta))
            if seen.intersection(slots):
                print("PASS common physical pool slot across restored children")
                return
            seen.update(slots)
        time.sleep(0.2)
    raise AssertionError("no shared physical pool slot observed across children")


def exercise(
    root,
    binary,
    probe,
    cpus,
    count,
    expect_copy_up,
    sync_case="pending",
    memory="384m",
    offload=False,
    leaves=(),
    pool=None,
):
    tree = root / "context/tree"
    for sub in ("dev", "proc", "sys", "etc", "run", "tmp"):
        (tree / sub).mkdir(parents=True)
    shutil.copy2(probe, tree / "probe")
    (tree / "image-data").write_bytes(bytes([83]) * 4096)
    (root / "context/Dockerfile").write_text('FROM scratch\nCOPY tree/ /\nENTRYPOINT ["/probe"]\n')
    env = dict(
        os.environ,
        PVISOR_GUEST_KERNEL="rust-native",
        PVISOR_REQUIRE_ROOT_WAL="1",
        PVISOR_STARTUP_PROFILE="1",
        PVISOR_STARTUP_TIMING="1",
        PVISOR_DOCKER_HOME=str(root / "store"),
        PVISOR_IMAGE_STORE=str(root / "images"),
        PVISOR_CACHE_LOCATION=str(root / "cache"),
    )

    def run(*args, reject=None, cleanup=False):
        result = subprocess.run(
            [binary, *args], cwd=root, env=env, capture_output=True, text=True, timeout=45
        )
        if reject:
            assert result.returncode and reject in result.stderr, (args, result.stderr)
        elif result.returncode and not cleanup:
            raise RuntimeError(args, result.stderr[-2000:])
        return result.stdout.strip()

    def guest(name, *args):
        return run("exec", name, "/probe", *args)

    def wait(name, expected):
        deadline = time.monotonic() + 12
        while time.monotonic() < deadline:
            if guest(name, "get") == expected:
                return
            time.sleep(0.1)
        raise RuntimeError(name, expected)

    def start(name):
        run(
            "run",
            "-d",
            "--name",
            name,
            "--branchable",
            "--network",
            "none",
            "--cpus",
            str(cpus),
            "--memory",
            memory,
            "fork:local",
        )
        wait(name, "ready")
        guest(name, "set", "prime")
        wait(name, "prime:71:71")

    def published(expected):
        seeds = list((root / "store/instances").glob("*/upper/seed"))
        values = []
        for seed in seeds:
            data = seed.read_bytes()
            assert len(data) == 24 << 20 and data[1:] == bytes([42]) * (len(data) - 1), seed
            values.append(data[0])
        assert sorted(values) == sorted(expected), values

    def cow_files(total, changed):
        roots = [p.parents[2] for p in (root / "store/instances").glob("*/work/branch-wal/objects")]
        assert len(roots) == total, roots
        for name, size, value, dirty in (
            ("seed", 24 << 20, 42, changed),
            ("stable", 1 << 18, 17, 0),
        ):
            pins = []
            private = set()
            for instance in roots:
                (pin,) = [
                    p
                    for p in (instance / "work/branch-wal/objects").iterdir()
                    if p.stat().st_size == size
                ]
                meta = pin.stat()
                assert not meta.st_mode & 0o222
                pins.append((meta.st_dev, meta.st_ino))
                upper = (instance / "upper" / name).stat()
                if not os.path.samestat(meta, upper):
                    private.add((upper.st_dev, upper.st_ino))
            assert len(set(pins)) == 1 and len(private) == dirty, (name, pins, private, dirty)
            assert pin.read_bytes() == bytes([value]) * size

    owners = {}

    def round_trip(name):
        if name in owners:
            owners[name].call("offload", "offloaded")
            owners[name].call("status", "offloaded")
            owners[name].call("resume", "running")
        elif offload:
            run("container", "offload", name)
            run("container", "resume", name)

    children = [f"child{i}" for i in range(count)]
    try:
        run("build", "--network", "none", "-t", "fork:local", "context")
        start("parent")
        run("container", "offload", "parent", reject="created with --offload")
        before, index = mappings(binary, root, 1, "source")
        assert before > 24 << 20, before
        if sync_case == "pending":
            guest("parent", "pending")  # No fsync or syncfs from the workload.
        else:
            guest("parent", "synced")
            if sync_case == "tmpfs":
                run("exec", "-e", "TMPDIR=/dev/shm", "parent", "/probe", "scratch")
        instances = root / "store/instances"
        visible = list(instances.glob("*/upper/pending"))
        assert len(visible) == int(sync_case != "pending"), visible
        if visible:
            assert visible[0].read_bytes() == b"before fork"
        start_ns = time.monotonic_ns()
        flags = ["--offload"] if offload else []
        for leaf in leaves:
            flags.extend(["--pressure-cgroup", leaf])
        if pool:
            flags.extend(["--memory-pool", pool])
        run("container", "branch", "parent", *flags, "--names", *children)
        branch_us = (time.monotonic_ns() - start_ns) // 1000
        if leaves:
            for name, leaf in zip(children, leaves, strict=True):
                cid = json.loads(run("container", "inspect", name))[0]["Id"]
                owners[name] = PressureChild(instances, cid, leaf)
        marks = {}
        pattern = r"stage=oci-fork[.]source[.]sync[.](sent|ready) monotonic_us=(\d+)"
        for log in instances.glob("*/*.log"):
            for stage, stamp in re.findall(pattern, log.read_text(errors="replace")):
                if int(stamp) >= start_ns // 1000:
                    marks[stage] = int(stamp)
        sync_us = marks["ready"] - marks["sent"]
        assert 0 <= sync_us <= branch_us, (marks, branch_us)
        print(f"sync_case={sync_case} source_sync_us={sync_us} branch_us={branch_us}")
        pending = list((root / "store/instances").glob("*/upper/pending"))
        assert len(pending) == count + 1
        assert all(path.read_bytes() == b"before fork" for path in pending)
        print(f"PASS branch publishes {sync_case} root writes")
        for name in children:
            wait(name, "prime:71:71")
        published([42] * (count + 1))
        cow_files(count, 0)
        frozen, current = mappings(binary, root, count + 1, "frozen")
        assert current == index
        assert frozen < (count + 1) * (2 << 20), frozen
        shared, digest = shared_file(root, count, "window")
        checkpoint = shared_file(root, count, "checkpoint")
        print(f"checkpoint_bytes={checkpoint[0]}")
        verify_restore_profile(root, count)
        guest("parent", "set", "99")
        wait("parent", "99:99:71")
        assert guest("parent", "check") == "99"
        published([42] * count + [99])
        run("container", "branch", "parent", "--names", "later")
        assert guest("later", "check") == "99"
        verify_restore_profile(root, count + 1)
        run("container", "offload", "later", reject="created with --offload")
        run("stop", "later")
        (root / "replacement").write_bytes(b"must stay private")
        run("cp", "replacement", "later:/seed", reject="use running cp")
        run("cp", "later:/seed", "copied")
        assert (root / "copied").read_bytes() == bytes([99]) + bytes([42]) * ((24 << 20) - 1)
        print("PASS stopped cp refuses pinned writes and permits reads")
        run("rm", "-f", "later")
        run("rm", "-f", "parent")
        assert shared_file(root, count, "window") == (shared, digest)
        assert shared_file(root, count, "checkpoint") == checkpoint
        private, current = mappings(binary, root, count, "ready")
        assert current == index
        assert private < count * (2 << 20), private
        draws = [bytes.fromhex(guest(name, "random")) for name in children]
        assert all(len(draw) == 32 for draw in draws) and len(set(draws)) == count
        print("PASS independent child urandom draws")
        if pool:
            for name in children:
                guest(name, "set", "share")
                wait(name, "share:71:71")
            verify_pool(owners)
        for i, name in enumerate(children, 10):
            assert guest(name, "check") == "42"
            round_trip(name)
            guest(name, "set", "read")
            wait(name, "read:71:71")
            cow_files(count, i - 10)
            guest(name, "set", str(i))
            wait(name, f"{i}:{i}:71")
            cow_files(count, i - 9)
            guest(name, "set", "append")
            wait(name, f"append:{i}:71")
        published(range(10, 10 + count))
        cow_files(count, count)
        if expect_copy_up:
            verify_copy_up(root, 24 << 20, count, expect_copy_up)
        print(f"COW seed=24MiB shared_inodes=1 private_after_write={count} stable_inodes=1")
        after, current = mappings(binary, root, count, "append")
        assert current == index
        assert count * (2 << 20) <= after - private < count * (3 << 20), (after, private)
        assert shared_file(root, count, "window") == (shared, digest)
        assert shared_file(root, count, "checkpoint") == checkpoint
        print(
            f"WAL allocated bytes source={before} shared={shared} frozen={frozen} "
            f"private={private} after={after}"
        )
        for i, name in enumerate(children, 10):
            round_trip(name)
            guest(name, "set", "verify")
            wait(name, f"verify:{i}:71")
            assert guest(name, "check") == str(i)
            run("rm", "-f", name)
            remaining = count - (i - 9)
            if remaining:
                cow_files(remaining, remaining)

    except Exception:
        for log in (root / "store/instances").glob("*/*.log"):
            print(log.name, log.read_text(errors="replace")[-1000:])
        raise
    finally:
        for name in ("parent", *children, "later"):
            run("rm", "-f", name, cleanup=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("probe", type=Path)
    parser.add_argument("--cpus", type=int, choices=(1, 2), default=1)
    parser.add_argument("--children", type=int, choices=(2, 3, 4), default=4)
    parser.add_argument(
        "--sync-case",
        choices=("pending", "clean", "tmpfs"),
        default="pending",
        help="fork after an unsynced write, a synced write or synced write plus tmpfs scratch",
    )
    parser.add_argument(
        "--expect-copy-up",
        choices=("reflink", "copy"),
        help="check physical extent sharing on 4 KiB XFS or ext4",
    )
    parser.add_argument("--memory", choices=("384m", "8g"), default="384m")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--offload", action="store_true", help="offload twice per child")
    mode.add_argument("--pressure-cgroup", type=Path, action="append", default=[])
    parser.add_argument("--memory-pool", type=Path)
    args = parser.parse_args()
    if (args.memory_pool or args.pressure_cgroup) and len(args.pressure_cgroup) != args.children:
        parser.error("supply one --pressure-cgroup per child for managed mode")
    for path in (args.binary, args.probe):
        if not path.is_file() or not os.access(path, os.X_OK):
            parser.error(f"expected executable at {path}")
    with tempfile.TemporaryDirectory(prefix="wal-fork-") as directory:
        exercise(
            Path(directory),
            args.binary.resolve(),
            args.probe.resolve(),
            args.cpus,
            args.children,
            args.expect_copy_up,
            args.sync_case,
            args.memory,
            args.offload,
            [leaf.resolve(strict=True) for leaf in args.pressure_cgroup],
            args.memory_pool.resolve(strict=True) if args.memory_pool else None,
        )
    print(f"PASS root WAL fork, {args.cpus} vCPU, {args.children} children")
