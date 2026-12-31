# SPDX-License-Identifier: MPL-2.0
"""Run in a native guest with an unchanged image file of at least 4 MiB + 17 bytes."""

import ctypes
import errno
import mmap
import os
import sys
import unittest

LIMIT = 1 << 20


class ImageRead(unittest.TestCase):
    def setUp(self):
        file = open(IMAGE, "rb", buffering=0)
        self.addCleanup(file.close)
        self.fd = file.fileno()
        self.size = os.fstat(self.fd).st_size
        self.assertGreaterEqual(self.size, 4 * LIMIT + 17)
        self.reference = b"".join(os.pread(self.fd, 65536, i * 65536) for i in range(65))
        self.assertGreaterEqual(len(self.reference), 4 * LIMIT + 17)

    def test_boundary_and_offset(self):
        for n in (0, LIMIT - 1, LIMIT, LIMIT + 1, 2 * LIMIT + 3, 4 * LIMIT):
            with self.subTest(size=n):
                os.lseek(self.fd, 0, os.SEEK_SET)
                self.assertEqual(os.read(self.fd, n), self.reference[:n])
                self.assertEqual(os.pread(self.fd, n, 17), self.reference[17 : 17 + n])
                self.assertEqual(os.lseek(self.fd, 0, os.SEEK_CUR), n)

    def test_readv_eof(self):
        offset = self.size - LIMIT - 37
        os.lseek(self.fd, offset, os.SEEK_SET)
        expected = b"".join(os.pread(self.fd, 65536, offset + i * 65536) for i in range(17))
        first, last = bytearray(LIMIT + 1), bytearray(b"!" * 64)
        self.assertEqual(os.readv(self.fd, [first, last]), LIMIT + 37)
        self.assertEqual(first + last, expected + b"!" * 28)
        self.assertEqual(os.read(self.fd, LIMIT + 1), b"")

    def test_fault_after_first_chunk(self):
        with mmap.mmap(-1, LIMIT + mmap.PAGESIZE, flags=mmap.MAP_PRIVATE) as buf:
            ptr = ctypes.addressof(ctypes.c_char.from_buffer(buf))
            protect = ctypes.CDLL(None, use_errno=True).mprotect
            protect.argtypes = [ctypes.c_void_p, ctypes.c_size_t, ctypes.c_int]
            self.assertEqual(protect(ptr + LIMIT, mmap.PAGESIZE, 0), 0)
            self.assertEqual(os.readv(self.fd, [buf]), LIMIT)
            self.assertEqual(buf[:LIMIT], self.reference[:LIMIT])
            with memoryview(buf)[LIMIT:] as tail, self.assertRaises(OSError) as exc:
                os.readv(self.fd, [tail])
            self.assertEqual(exc.exception.errno, errno.EFAULT)
            self.assertEqual(os.lseek(self.fd, 0, os.SEEK_CUR), LIMIT)


if __name__ == "__main__":
    IMAGE = sys.argv.pop(1)
    unittest.main()
