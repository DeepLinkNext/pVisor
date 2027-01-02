"""Check real allocation on a disposable managed volume, not a staged root."""

import ctypes
import errno
import os
import sys
import tempfile
import unittest
from pathlib import Path

FALLOC_FL_KEEP_SIZE = 1
SIZE = 12 * 1024 * 1024


class VolumeAllocation(unittest.TestCase):
    def test_open_handle(self):
        libc = ctypes.CDLL(None, use_errno=True)
        libc.fallocate.argtypes = [ctypes.c_int, ctypes.c_int, ctypes.c_int64, ctypes.c_int64]
        for flags in (os.O_WRONLY, os.O_RDWR, os.O_RDWR | os.O_DIRECT):
            with self.subTest(flags=flags), tempfile.TemporaryDirectory(dir=sys.argv[1]) as tmp:
                path = Path(tmp) / "data"
                path.write_bytes(b"keep")
                fd = os.open(path, flags)
                try:
                    self.assertEqual(libc.fallocate(fd, FALLOC_FL_KEEP_SIZE, 0, SIZE), 0)
                    self.assertEqual(os.fstat(fd).st_size, 4)
                    os.posix_fallocate(fd, 4096, SIZE)
                    self.assertEqual(os.fstat(fd).st_size, 4096 + SIZE)
                    self.assertEqual(os.lseek(fd, 0, os.SEEK_CUR), 0)
                finally:
                    os.close(fd)
                with path.open("rb") as f:
                    self.assertEqual(f.read(8), b"keep\0\0\0\0")
                    self.assertEqual(libc.fallocate(f.fileno(), 0, 0, SIZE), -1)
                    self.assertEqual(ctypes.get_errno(), errno.EBADF)


if __name__ == "__main__":
    unittest.main(argv=[sys.argv[0]])
