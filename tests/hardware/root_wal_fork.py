"""Exercise same-host OCI live fork with the Rust kernel and a private root WAL."""

import argparse
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path


def mappings(binary, root, count):
    rows = []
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
        if ram or wal:
            assert len(ram) == len(wal) == 1, (proc, ram, wal)
            rows.append((ram.pop(), wal.pop()))
    assert len(rows) == count, rows
    assert len({ram for ram, _ in rows}) == 1, rows
    assert len({wal for _, wal in rows}) == count, rows


def exercise(root, binary, probe, cpus, count):
    tree = root / "context/tree"
    for sub in ("dev", "proc", "sys", "etc", "run", "tmp"):
        (tree / sub).mkdir(parents=True)
    shutil.copy2(probe, tree / "probe")
    (root / "context/Dockerfile").write_text('FROM scratch\nCOPY tree/ /\nENTRYPOINT ["/probe"]\n')
    env = dict(
        os.environ,
        PVISOR_GUEST_KERNEL="rust-native",
        PVISOR_REQUIRE_ROOT_WAL="1",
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
            "run", "-d", "--name", name, "--branchable", "--network", "none",
            "--cpus", str(cpus), "--memory", "384m", "fork:local",
        )
        wait(name, "ready")
        guest(name, "set", "prime")
        wait(name, "prime:71:71")

    def published(expected):
        seeds = list((root / "store/instances").glob("*/upper/seed"))
        values = []
        for seed in seeds:
            data = seed.read_bytes()
            assert len(data) == 2 << 20 and data[1:] == bytes([42]) * (len(data) - 1), seed
            values.append(data[0])
        assert sorted(values) == sorted(expected), values

    children = [f"child{i}" for i in range(count)]
    try:
        run("build", "--network", "none", "-t", "fork:local", "context")
        start("parent")
        run(
            "container", "branch", "parent", "--offload", "--names", "denied",
            reject="does not support offload",
        )
        run("container", "branch", "parent", "--names", *children)
        for name in children:
            wait(name, "prime:71:71")
        published([42] * (count + 1))
        guest("parent", "set", "99")
        wait("parent", "99:99:71")
        assert guest("parent", "check") == "99"
        published([42] * count + [99])
        run("rm", "-f", "parent")
        mappings(binary, root, count)
        for i, name in enumerate(children, 10):
            assert guest(name, "check") == "42"
            guest(name, "set", "read")
            wait(name, "read:71:71")
            guest(name, "set", str(i))
            wait(name, f"{i}:{i}:71")
        published(range(10, 10 + count))
        for i, name in enumerate(children, 10):
            guest(name, "set", "verify")
            wait(name, f"verify:{i}:71")
            assert guest(name, "check") == str(i)
            run("rm", "-f", name)

        start("large")
        guest("large", "set", "oversize")
        wait("large", "oversize:71:71")
        run("container", "branch", "large", "--names", "denied", reject="8 MiB")
        assert guest("large", "check") == "42"
        guest("large", "set", "98")
        wait("large", "98:98:71")
        assert guest("large", "check") == "98"
    except Exception:
        for log in (root / "store/instances").glob("*/*.log"):
            print(log.name, log.read_text(errors="replace")[-1000:])
        raise
    finally:
        for name in ("parent", *children, "large", "denied"):
            run("rm", "-f", name, cleanup=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("probe", type=Path)
    parser.add_argument("--cpus", type=int, choices=(1, 2), default=1)
    parser.add_argument("--children", type=int, choices=(2, 3, 4), default=4)
    args = parser.parse_args()
    for path in (args.binary, args.probe):
        if not path.is_file() or not os.access(path, os.X_OK):
            parser.error(f"expected executable at {path}")
    with tempfile.TemporaryDirectory(prefix="wal-fork-") as directory:
        exercise(Path(directory), args.binary.resolve(), args.probe.resolve(), args.cpus, args.children)
    print(f"PASS root WAL fork, {args.cpus} vCPU, {args.children} children")
