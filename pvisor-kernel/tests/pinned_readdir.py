"""Check an expendable multi-page directory in a disposable WAL guest."""

import os
import sys
from pathlib import Path


def listing(root):
    with os.scandir(root) as stream:
        entries = list(stream)
    rows = {}
    for entry in entries:
        assert entry.name not in rows
        st = os.lstat(entry.path)
        if entry.is_file(follow_symlinks=False):
            assert entry.inode() == st.st_ino, entry.name
        rows[entry.name] = (st.st_ino, st.st_mode, st.st_size)
    return rows


def main(root):
    if not __debug__:
        raise SystemExit("enable assertions")
    initial = listing(root)
    assert len(initial) > 256 and initial == listing(root)
    files = [root / name for name in initial if name.endswith(".go")]
    assert len(files) >= 3
    lower, deleted, moved = files[:3]
    new = root / "pvisor-readdir-renamed"
    assert not new.exists()
    original = lower.read_bytes()
    os.utime(lower, ns=(1700000000123456789,) * 2)
    assert listing(root) == initial
    deleted.unlink()
    moved.rename(new)
    with lower.open("ab") as target:
        target.write(b"!")
    for _ in range(2):
        current = listing(root)
        assert set(current) == (set(initial) - {deleted.name, moved.name}) | {new.name}
        assert lower.read_bytes() == original + b"!"
        assert current[lower.name][2] == len(original) + 1
        os.sync()
    print("PINNED_READDIR_OK", len(initial))


if __name__ == "__main__":
    main(Path(sys.argv[1]))
