# SPDX-License-Identifier: MPL-2.0
"""Run inside a disposable native OverlayFS guest with a WAL upper."""

import mmap
import os
import tempfile
import unittest
from pathlib import Path

PAGE = mmap.PAGESIZE


class MappedWrite(unittest.TestCase):
    def test_reclaim_after_journal_write(self):
        for live, whole in ((False, False), (True, False), (True, True)):
            with self.subTest(live=live, whole=whole), tempfile.TemporaryDirectory() as tmp:
                self.check_write(Path(tmp), live, whole)

    def check_write(self, root, live, whole):
        path = root / "image"
        expected = bytearray(b"A" * (3 * PAGE))
        expected[:4] = b"\x7fELF"
        with path.open("w+b", buffering=0) as out:
            fd = out.fileno()
            out.truncate(len(expected))
            with mmap.mmap(fd, len(expected), flags=mmap.MAP_SHARED) as mapping:
                mapping[:] = expected
                if not live:
                    mapping.close()
                start, patch = (0, b"B" * PAGE) if whole else (PAGE // 2, b"BuildID")
                self.assertEqual(os.pwrite(fd, patch, start), len(patch))
                expected[start : start + len(patch)] = patch
                if live:
                    mapping[8:11] = b"new"
                    expected[8:11] = b"new"
                self.assertEqual(os.pread(fd, len(expected), 0), expected)

                # Exceed the 16 MiB WAL clean-page budget with a different inode.
                with (root / "pressure").open("wb", buffering=0) as pressure:
                    chunk = b"C" * (256 << 10)
                    for _ in range(128):
                        self.assertEqual(pressure.write(chunk), len(chunk))
                self.assertEqual(os.pread(fd, len(expected), 0), expected)
                if live:
                    self.assertEqual(mapping[:], expected)
            os.fsync(fd)
        self.assertEqual(path.read_bytes(), expected)


if __name__ == "__main__":
    unittest.main()
