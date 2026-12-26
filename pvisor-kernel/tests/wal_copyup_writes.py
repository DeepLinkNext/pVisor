# SPDX-License-Identifier: MPL-2.0
"""Overwrite three lower image files in a disposable native WAL guest."""

import argparse
import errno
import os
import stat
from pathlib import Path


def check_delayed_sync(fd):
    try:
        os.fsync(fd)
    except OSError as exc:
        if exc.errno != errno.ETIMEDOUT:
            raise
    else:
        raise AssertionError("expected the delayed barrier to time out at fsync")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--delayed-barrier",
        action="store_true",
        help="expect a host-injected timeout on the first root WAL barrier",
    )
    parser.add_argument("files", type=Path, nargs=3)
    args = parser.parse_args()
    if not __debug__:
        parser.error("run with assertions enabled")
    stats = [path.lstat() for path in args.files]
    assert len({(s.st_dev, s.st_ino) for s in stats}) == 3
    assert all(stat.S_ISREG(s.st_mode) and s.st_nlink == 1 for s in stats)
    assert all(0 < s.st_size <= 65536 for s in stats)
    truncate, edit, synchronous = args.files
    original = edit.read_bytes()
    last = synchronous.read_bytes()

    # Both the truncating open and the data-preserving copy-up must succeed
    # even when the first host barrier will take longer than the WAL deadline.
    truncate.write_bytes(b"replacement")
    with edit.open("r+b", buffering=0) as handle:
        assert handle.write(b"!") == 1
        assert truncate.read_bytes() == b"replacement"
        assert edit.read_bytes() == b"!" + original[1:]
        if args.delayed_barrier:
            check_delayed_sync(handle.fileno())
        os.fsync(handle.fileno())
        assert handle.write(b"?") == 1
        os.fdatasync(handle.fileno())

    fd = os.open(synchronous, os.O_WRONLY | os.O_SYNC)
    try:
        assert os.write(fd, b"#") == 1
    finally:
        os.close(fd)
    assert synchronous.read_bytes() == b"#" + last[1:]
    assert edit.read_bytes() == b"!?" + original[2:]
    assert truncate.read_bytes() == b"replacement"
    print("WAL_COPYUP_OK")


if __name__ == "__main__":
    main()
