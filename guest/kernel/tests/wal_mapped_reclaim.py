# SPDX-License-Identifier: MPL-2.0
"""Run in a quiet RNGK WAL upper with at least 2 GiB RAM and a writable cwd."""

import mmap
import os
import tempfile
import time
import unittest


def available_kib():
    with open("/proc/meminfo") as info:
        return next(int(row.split()[1]) for row in info if row.startswith("MemAvailable:"))


class MappedReclaim(unittest.TestCase):
    def test_unmap_without_another_file_write(self):
        page = mmap.PAGESIZE
        block = b"".join(bytes([i]) * page for i in range(256))
        size = 96 * len(block)
        expected = 96 * sum(range(256))
        with tempfile.NamedTemporaryFile(dir=".") as f:
            for _ in range(96):
                f.write(block)
            f.flush()
            os.fsync(f.fileno())
            with mmap.mmap(f.fileno(), size, access=mmap.ACCESS_COPY) as view:
                self.assertEqual(sum(view[::page]), expected)
                child = os.fork()
                if not child:
                    view[0] = 1
                    os._exit(int(sum(view[::page]) != expected + 1))
                self.assertEqual(os.waitpid(child, 0)[1], 0)
                # One process has unmapped the file. The other still uses it.
                time.sleep(1)
                self.assertEqual(sum(view[::page]), expected)
                mapped = available_kib()

            # Keep both the descriptor and the file alive. No new WAL
            # admissions should be needed to recycle the unmapped pages.
            deadline = time.monotonic() + 6
            while time.monotonic() < deadline:
                time.sleep(0.1)
                released = available_kib() - mapped
                if released >= size // 2048:
                    break
            self.assertGreaterEqual(released, size // 2048)
            f.seek(0)
            for _ in range(96):
                self.assertEqual(f.read(len(block)), block)


if __name__ == "__main__":
    unittest.main()
