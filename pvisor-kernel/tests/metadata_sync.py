"""Run as root in a disposable WAL guest with three single-link lower files."""

import ctypes
import os
import sys
import time
from pathlib import Path


def sync_after_drop(fd, whole_mount):
    pid = os.fork()
    if pid == 0:
        os.setgroups([])
        os.setgid(65534)
        os.setuid(65534)
        if whole_mount:
            libc = ctypes.CDLL(None, use_errno=True)
            assert libc.syncfs(fd) == 0, ctypes.get_errno()
        else:
            os.fsync(fd)
        try:
            os.utime(fd, ns=(1, 1))
        except PermissionError:
            pass
        else:
            raise AssertionError("sync granted permission to change the file time")
        os._exit(0)
    assert os.waitpid(pid, 0) == (pid, 0)


def deferred_updates():
    with open("/proc/stat") as stream:
        for line in stream:
            if line.startswith("pvisor_metadata_updates "):
                return int(line.split()[1])
    raise AssertionError("missing metadata counter")


def attrs(st):
    return st.st_uid, st.st_gid, st.st_mode, st.st_mtime_ns, st.st_ctime_ns


def main(paths):
    if not __debug__ or len(set(paths)) != 3 or len(paths) != 3 or os.geteuid():
        raise SystemExit("run as root with three distinct expendable lower files")
    stamp = 1_700_000_000_123_456_789
    for whole_mount, path in zip((False, True), paths[:2]):
        original = path.read_bytes()
        assert original and path.stat().st_nlink == 1 and path.stat().st_uid != 65534
        with path.open("rb") as handle:
            updates = deferred_updates()
            os.utime(path, ns=(stamp, stamp))
            assert deferred_updates() == updates + 1
            if whole_mount:
                os.utime(path.parent, ns=(stamp - 1, stamp - 1))
            before = attrs(path.stat())
            parent = attrs(path.parent.stat())
            time.sleep(0.1)
            sync_after_drop(handle.fileno(), whole_mount)
            assert attrs(os.fstat(handle.fileno())) == before
            assert attrs(path.stat()) == before
            assert attrs(path.parent.stat()) == parent
            assert handle.read() == original
    # The following user rename must still change the directory time.
    moved = path.with_name(path.name + ".moved")
    assert not moved.exists()
    path.rename(moved)
    assert moved.parent.stat().st_mtime_ns != stamp - 1
    remove = paths[2]
    original = remove.read_bytes()
    assert original and remove.stat().st_nlink == 1
    with remove.open("rb") as handle:
        updates = deferred_updates()
        os.utime(remove, ns=(stamp, stamp))
        assert deferred_updates() == updates + 1
        remove.unlink()
        fd = handle.fileno()
        os.utime(fd, ns=(stamp, stamp + 10))
        assert os.fstat(fd).st_mtime_ns == stamp + 10
        assert not remove.exists()
        remove.write_bytes(b"replacement")
        replacement = attrs(remove.stat())
        os.utime(fd, ns=(stamp, stamp + 11))
        assert os.fstat(fd).st_mtime_ns == stamp + 11
        assert attrs(remove.stat()) == replacement
        assert remove.read_bytes() == b"replacement"
        assert handle.read() == original
    print("METADATA_SYNC_OK")


if __name__ == "__main__":
    main([Path(s) for s in sys.argv[1:]])
