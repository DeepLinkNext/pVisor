"""Exercise the Linux x86-64 firmware in a disposable guest."""

import os
import subprocess
import unittest


class DamonReclaimTests(unittest.TestCase):
    @unittest.skipUnless(os.getenv("PVISOR_TEST_DAMON_IMAGE"), "requires a Linux/KVM test image")
    def test_reclaim_is_opt_in_and_installs_a_scheme(self):
        # A running kdamond alone does not prove that the scheme survived commit.
        probe = """
cd /sys/module/damon_reclaim/parameters
test "$(cat enabled)" = N
test "$(cat kdamond_pid)" = -1
test "$(cat bytes_reclaim_tried_regions)" = 0
echo Y > skip_anon
echo 100000 > min_age
echo 1000 > wmarks_high
echo 1000 > wmarks_mid
echo 0 > wmarks_low
echo Y > enabled
test "$(cat kdamond_pid)" -gt 0
for i in 1 2 3 4 5 6 7 8 9 10; do
    test "$(cat bytes_reclaim_tried_regions)" -gt 0 && break
    sleep 1
done
test "$(cat bytes_reclaim_tried_regions)" -gt 0
echo N > enabled
test "$(cat enabled)" = N
test "$(cat kdamond_pid)" = -1
"""
        subprocess.run(
            [
                os.getenv("PVISOR_TEST_CLI", "pvisor"),
                "run",
                "--rm",
                "--network",
                "none",
                "--user",
                "0",
                "--memory",
                "1g",
                "--entrypoint",
                "/bin/sh",
                os.environ["PVISOR_TEST_DAMON_IMAGE"],
                "-ec",
                probe,
            ],
            env={**os.environ, "PVISOR_GUEST_KERNEL": "linux"},
            check=True,
            timeout=180,
        )
