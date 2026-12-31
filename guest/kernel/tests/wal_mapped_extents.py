# SPDX-License-Identifier: MPL-2.0
"""Run inside a disposable native OverlayFS guest with a WAL upper."""

import mmap
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

PAGE = mmap.PAGESIZE


class MappedExtents(unittest.TestCase):
    def test_sparse_shared_copy(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "sparse"
            target = Path(tmp) / "copy"
            with path.open("w+b", buffering=0) as out:
                fd = out.fileno()
                out.truncate(4 * PAGE)
                os.pwrite(fd, b"A" * PAGE, 0)
                os.pwrite(fd, b"D" * PAGE, 3 * PAGE)
                with mmap.mmap(fd, 4 * PAGE, flags=mmap.MAP_SHARED) as shared:
                    shared[PAGE : 2 * PAGE] = b"B" * PAGE
                    self.assertEqual(os.lseek(fd, 0, os.SEEK_HOLE), 2 * PAGE)
                    self.assertEqual(os.lseek(fd, 2 * PAGE, os.SEEK_DATA), 3 * PAGE)
                    subprocess.run(["cp", path, target], check=True)
                    self.assertEqual(target.read_bytes(), shared[:])
                    shared[PAGE] = ord("Z")
                    shared.flush()
                    shared[PAGE + 1] = ord("Y")
                with mmap.mmap(fd, 4 * PAGE, flags=mmap.MAP_PRIVATE) as private:
                    private[2 * PAGE] = ord("X")
                os.fsync(fd)
                self.assertEqual(os.lseek(fd, 0, os.SEEK_HOLE), 2 * PAGE)
                self.assertEqual(os.pread(fd, 2, PAGE), b"ZY")
                self.assertEqual(os.pread(fd, 1, 2 * PAGE), b"\0")

    def test_partial_last_page(self):
        with tempfile.TemporaryFile() as out:
            size = PAGE + 7
            out.truncate(size)
            with mmap.mmap(out.fileno(), size, flags=mmap.MAP_SHARED) as shared:
                shared[-7:] = b"payload"
                shared.flush()
            os.fsync(out.fileno())
            self.assertEqual(os.fstat(out.fileno()).st_size, size)
            self.assertEqual(os.pread(out.fileno(), 8, PAGE), b"payload")


if __name__ == "__main__":
    unittest.main()
