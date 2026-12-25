# SPDX-License-Identifier: MPL-2.0
"""Host contracts for stateful syscall comparisons."""

import unittest

from syscall_sequences import DIRECTED, SCENARIOS, parse, schedule, verdict


class SyscallSequenceTests(unittest.TestCase):
    def test_file_operations_are_paired_and_replayable(self):
        full = list(schedule(291, 12, None))
        self.assertEqual(full, list(schedule(291, 12, None)))
        self.assertNotEqual(full, list(schedule(2026, 12, None)))
        filtered = schedule(291, 12, ["root.file", "shm.file"])
        for turn, (batch, files) in enumerate(zip(full, filtered, strict=True)):
            self.assertCountEqual([t.split(":")[0] for t in batch], SCENARIOS)
            self.assertEqual(files, [t for t in batch if ".file:" in t])
            self.assertEqual(files[0].split(":")[1:], files[1].split(":")[1:])
            ops = files[0].split(":")[2]
            if turn < len(DIRECTED):
                self.assertEqual(ops, DIRECTED[turn])
            else:
                self.assertEqual(len(ops), 28)
                self.assertEqual("".join(c for c in ops if c in "lmux"), "lmux")

    def test_incomplete_steps_fail_closed(self):
        token = "root.file:6:at"
        head = f"aarch64 6.12.109\nbegin {token}\n"
        tail = f"end {token}\n"
        rows = "a 0 append=1\nt -1 size=6\n"
        self.assertEqual(parse(head + rows + tail, [token])[1][token][1], ("t", -1, "size=6"))
        for output in (
            head + rows,
            head + tail,
            head + rows + rows + tail,
            head + rows + tail + "extra\n",
            head + rows.replace("t -1", "a -1") + tail,
            head + rows.replace("-1", "invalid") + tail,
            head + rows + "end another\n",
        ):
            with self.subTest(output=output), self.assertRaises(ValueError):
                parse(output, [token])

    def test_same_return_can_mask_different_data(self):
        a = ("t", 0, "size=1")
        self.assertEqual(verdict(a, a), "same")
        self.assertEqual(verdict(a, ("t", 0, "size=6")), "different_state")
        self.assertEqual(verdict(a, ("t", -1, "size=6")), "different_return")
        with self.assertRaises(ValueError):
            verdict(a, ("s", 0, "size=1"))
