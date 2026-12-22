"""Run only in a disposable WAL guest, with six expendable image files."""

import os
import sys
from pathlib import Path


def counters():
    with open("/proc/stat") as stream:
        return {
            key: int(value)
            for line in stream
            if line.startswith("pvisor_") and len(line.split()) == 2
            for key, value in [line.split()]
        }


def main(paths):
    if not __debug__ or len(paths) != 6 or len(set(paths)) != 6:
        raise SystemExit("provide six distinct disposable lower files with assertions enabled")
    before = counters()
    assert "pvisor_metadata_updates" in before
    original = [path.read_bytes() for path in paths]
    assert all(original) and all(p.stat().st_nlink == 1 for p in paths)
    stamp = 1_700_000_000_123_456_789
    for i, path in enumerate(paths):
        with path.open("rb") as handle:
            os.utime(path, ns=(stamp, stamp + i))
            assert os.fstat(handle.fileno()).st_mtime_ns == stamp + i
            assert handle.read() == original[i]
        assert path.stat().st_mtime_ns == stamp + i
    after = counters()
    assert after["pvisor_metadata_updates"] - before["pvisor_metadata_updates"] == 6
    for key in ("pvisor_copyup_bytes", "pvisor_wal_sync_requests"):
        assert before[key] == after[key], key

    write, rename, remove, flush, link, concurrent = paths
    with write.open("r+b") as handle:
        assert write.stat().st_mtime_ns == stamp
        handle.write(b"!")
    assert write.read_bytes() == b"!" + original[0][1:]
    moved = rename.with_name(rename.name + ".moved")
    alias = link.with_name(link.name + ".alias")
    assert not moved.exists() and not alias.exists()
    rename.rename(moved)
    assert moved.stat().st_mtime_ns == stamp + 1
    with remove.open("rb") as handle:
        remove.unlink()
        assert os.fstat(handle.fileno()).st_mtime_ns == stamp + 2
        os.utime(handle.fileno(), ns=(stamp, stamp + 10))
        assert os.fstat(handle.fileno()).st_mtime_ns == stamp + 10
        assert not remove.exists()
        remove.write_bytes(b"replacement")
        replacement = remove.stat()
        os.utime(handle.fileno(), ns=(stamp, stamp + 11))
        assert os.fstat(handle.fileno()).st_mtime_ns == stamp + 11
        assert remove.stat().st_mtime_ns == replacement.st_mtime_ns
        assert remove.read_bytes() == b"replacement"
        remove.unlink()
        assert handle.read() == original[2]
    with flush.open("rb") as handle:
        os.fsync(handle.fileno())
    assert flush.stat().st_mtime_ns == stamp + 3
    os.link(link, alias)
    assert alias.stat().st_ino == link.stat().st_ino
    assert alias.stat().st_mtime_ns == stamp + 4

    pid = os.fork()
    if pid == 0:
        with concurrent.open("r+b") as handle:
            handle.write(b"?")
        os._exit(0)
    for i in range(16):
        os.utime(concurrent, ns=(stamp, stamp + i))
    assert os.waitpid(pid, 0)[1] == 0
    os.sync()
    assert concurrent.read_bytes() == b"?" + original[5][1:]
    assert not remove.exists() and not rename.exists()
    assert moved.read_bytes() == original[1]
    assert flush.read_bytes() == original[3]
    assert alias.read_bytes() == original[4]
    print("METADATA_COPYUP_OK")


if __name__ == "__main__":
    main([Path(s) for s in sys.argv[1:]])
