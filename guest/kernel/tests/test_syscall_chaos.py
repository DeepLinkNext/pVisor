# SPDX-License-Identifier: MPL-2.0
"""Host contracts for the ARM64 differential runner."""

import unittest

from syscall_chaos import ABI, classify, dispatch, parse, schedule


class SyscallChaosTests(unittest.TestCase):
    def test_schedule_covers_each_abi_number_once_per_round(self):
        self.assertEqual(len(ABI), 318)
        self.assertEqual(len(set(ABI.values())), len(ABI))
        self.assertEqual(ABI[38], "renameat")
        self.assertEqual(ABI[437], "openat2")
        self.assertTrue({38, 437, 458} <= dispatch() <= ABI.keys())
        for mode, batch in enumerate(schedule(291, 3, None)):
            self.assertCountEqual([int(token.split(":")[0]) for token in batch], list(ABI))
            self.assertTrue(all(int(token.split(":")[1]) == mode for token in batch))

    def test_filter_replays_inputs_even_after_shuffling(self):
        full = list(schedule(291, 6, None))
        self.assertEqual(full, list(schedule(291, 6, None)))
        self.assertNotEqual(full, list(schedule(2026, 6, None)))
        for batch, selected in zip(full, schedule(291, 6, ["listen", "fchown"]), strict=True):
            self.assertEqual(selected, [t for t in batch if t.startswith(("201:", "55:"))])

    def test_incomplete_or_misaligned_output_is_not_a_match(self):
        batch = ["1:0:1", "2:0:2"]
        header = "aarch64 6.12.109\n"
        a, b = "1:0:1 0/0\n", "2:0:2 -38/0\n"
        self.assertEqual(parse(header + a + b, batch)[1][batch[1]], "-38/0")
        for output in (a, a + a, b + a, a + b + b, a + "2:0:2 missing\n"):
            with self.subTest(output=output), self.assertRaises(ValueError):
                parse(header + output, batch)

    def test_compare_state_and_support_separately(self):
        self.assertEqual(classify("0/1", "0/1"), "same")
        self.assertEqual(classify("0/1", "0/0"), "different")
        self.assertEqual(classify("-9/0", "-22/0"), "different")
        self.assertEqual(classify("-38/0", "-38/0"), "both_enosys")
        self.assertEqual(classify("-22/0", "-38/0"), "rngk_enosys")
        self.assertEqual(classify("-38/0", "0/0"), "linux_enosys")
