# SPDX-License-Identifier: MPL-2.0
"""Exercise three distinct fresh lower files inside a disposable fork."""

import argparse
import mmap
import os
import stat
import tempfile
from pathlib import Path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("files", nargs=3, type=Path, metavar="FILE")
    args = parser.parse_args()
    if not __debug__:
        parser.error("run with assertions enabled")
    attrs = [path.lstat() for path in args.files]
    assert len({(s.st_dev, s.st_ino) for s in attrs}) == 3
    assert all(stat.S_ISREG(s.st_mode) and s.st_nlink == 1 for s in attrs)
    assert all(65536 <= s.st_size <= 16 << 20 for s in attrs)
    link, timestamp, edit = args.files
    original = link.read_bytes()
    with tempfile.TemporaryDirectory(dir=link.parent) as directory:
        alias = Path(directory) / "alias"
        os.link(link, alias)
        assert link.samefile(alias) and alias.read_bytes() == original
        with alias.open("r+b", buffering=0) as handle:
            assert os.pwrite(handle.fileno(), b"alias", 7) == 5
            os.fsync(handle.fileno())
        assert link.read_bytes() == original[:7] + b"alias" + original[12:]

    before = timestamp.read_bytes()
    os.utime(timestamp, (1234567890, 1234567890))
    with timestamp.open("rb") as handle:
        os.fsync(handle.fileno())
    assert int(timestamp.stat().st_mtime) == 1234567890
    assert timestamp.read_bytes() == before

    expected = bytearray(edit.read_bytes())
    with edit.open("r+b", buffering=0) as handle:
        fd = handle.fileno()
        assert os.pwrite(fd, b"delta", 4095) == 5
        expected[4095:4100] = b"delta"
        os.fsync(fd)
        with mmap.mmap(fd, 0, access=mmap.ACCESS_READ) as pages:
            assert pages[:] == expected
        os.ftruncate(fd, 8107)
        os.ftruncate(fd, len(expected))
        expected[8107:] = bytes(len(expected) - 8107)
        os.fsync(fd)
    assert edit.read_bytes() == expected
    print("partial copy-up file checks passed")


if __name__ == "__main__":
    main()
