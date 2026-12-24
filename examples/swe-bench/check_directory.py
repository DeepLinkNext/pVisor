"""Exercise directory enumeration in the pinned Flask image, outside scored replays."""

import argparse
import os
import subprocess
from pathlib import Path

from run import BACKENDS, HERE, inputs

PROBE = r"""
import ctypes
import os
import struct
import subprocess
import tempfile

libc = ctypes.CDLL(None, use_errno=True)

def scan(fd, size):
    buf = ctypes.create_string_buffer(size)
    entries = []
    for _ in range(512):
        count = libc.getdents64(fd, buf, size)
        if count < 0:
            raise OSError(ctypes.get_errno(), "getdents64")
        if not count:
            return entries
        start = 0
        while start < count:
            ino, cookie, length, kind = struct.unpack_from("=QqHB", buf, start)
            assert 20 <= length <= count - start
            name = buf[start + 19:start + length].split(b"\0")[0].decode()
            entries.append((name, cookie, ino, kind))
            start += length
    raise AssertionError("directory cursor failed to reach EOF")

def check_resume(actual, expected):
    for entry, ref in zip(actual, expected, strict=True):
        name, cookie, ino, kind = entry
        assert (name, cookie, kind) == (ref[0], ref[1], ref[3]), (entry, ref)
        # Name-only FUSE READDIR uses FUSE_UNKNOWN_INO, unlike READDIRPLUS.
        if name in (".", "..") or 0xffffffff not in (ino, ref[2]):
            assert ino == ref[2], (entry, ref)

def check(path):
    fd = os.open(path, os.O_DIRECTORY)
    try:
        full = scan(fd, 4096)
        names = [name for name, *_ in full]
        assert sorted(names) == sorted([".", "..", *os.listdir(path)]), (path, names)
        for name, cookie, ino, kind in full:
            if name in (".", ".."):
                assert kind == 4 and ino == os.stat(os.path.join(path, name)).st_ino, (path, name, ino)
        os.lseek(fd, 0, os.SEEK_SET)
        check_resume(scan(fd, 64), full)
        for i in range(min(3, len(full))):
            os.lseek(fd, full[i][1], os.SEEK_SET)
            check_resume(scan(fd, 128), full[i + 1:])
    finally:
        os.close(fd)

os.chdir("/testbed")
check(".")
assert os.stat("..").st_nlink == 1, os.stat("..")
with tempfile.TemporaryDirectory(dir="/tmp") as directory:
    check(directory)
    for i in range(64):
        open(os.path.join(directory, str(i)), "w").close()
    check(directory)
for name, sectors in ((".", 0), (".editorconfig", 8), ("CHANGES.rst", 136)):
    assert os.stat(name).st_blocks == sectors, (name, os.stat(name).st_blocks)
print(subprocess.check_output(["ls", "-la"], text=True).splitlines()[0])
"""


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("backend", nargs="?", choices=(*BACKENDS, "all"), default="all")
    args = parser.parse_args()
    config, _ = inputs(HERE / "tasks/1")
    cli = Path(os.environ.get("PVISOR_BIN", HERE.parents[1] / "target/debug/pvisor")).resolve()
    for backend in BACKENDS if args.backend == "all" else [args.backend]:
        print(backend, flush=True)
        exe = "docker" if backend == "docker" else cli
        kernel = "rust-native" if backend == "rngk" else "linux"
        subprocess.run(
            [
                exe,
                "run",
                "--rm",
                "--network",
                "none",
                "--cpus",
                "2",
                "--memory",
                "4g",
                "--entrypoint",
                "/opt/miniconda3/bin/python",
                config["image"],
                "-I",
                "-B",
                "-c",
                PROBE,
            ],
            env=dict(os.environ, PVISOR_GUEST_KERNEL=kernel),
            check=True,
            timeout=120,
        )


if __name__ == "__main__":
    main()
