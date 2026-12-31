# SPDX-License-Identifier: MPL-2.0
"""Exercise one durability boundary on a disposable root WAL image file."""

import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path


def exercise(path, boundary):
    original = path.read_bytes()
    assert original and path.is_file() and not path.is_symlink()
    assert path.stat().st_nlink == 1
    timestamp = 1_700_000_000_123_456_789
    os.utime(path, ns=(timestamp, timestamp))
    assert path.stat().st_mtime_ns == timestamp
    assert path.read_bytes() == original

    expected = original
    with path.open("r+b", buffering=0) as promoted:
        fd = promoted.fileno()
        if boundary == "fsync":
            os.fsync(fd)
        elif boundary == "fdatasync":
            expected = bytes([original[0] ^ 1]) + original[1:]
            written = os.pwrite(fd, expected[:1], 0)
            assert written == 1
            os.fdatasync(fd)
        else:
            dest = path.with_name(path.name + ".renamed")
            assert not os.path.lexists(dest)
            path.rename(dest)
            assert not path.exists()
            path = dest
            libc = ctypes.CDLL(None, use_errno=True)
            if libc.syncfs(fd):
                raise OSError(ctypes.get_errno(), "syncfs")
        assert promoted.read() == expected
        assert path.read_bytes() == expected
    return str(path.absolute()), hashlib.sha256(expected).hexdigest()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("boundary", choices=("fsync", "fdatasync", "syncfs"))
    parser.add_argument("file", type=Path)
    args = parser.parse_args()
    assert "PVISOR_ROOT_WAL=1" in Path("/proc/cmdline").read_text()
    print(json.dumps([args.boundary, *exercise(args.file, args.boundary)]))
