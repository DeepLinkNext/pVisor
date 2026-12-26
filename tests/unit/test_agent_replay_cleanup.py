"""Check Linux guest helper ownership across nested sessions."""

import os
import subprocess
import sys
import unittest


@unittest.skipUnless(sys.platform == "linux", "Linux child subreaper")
class ReplayCleanupTests(unittest.TestCase):
    def test_timeout_reaps_other_groups_and_sessions(self):
        # Isolate the subreaper from the test runner and its other children.
        helper = """
from tests.hardware.agent_replay import guest
import os, subprocess, sys

guest.become_subreaper()
p = subprocess.Popen([sys.executable, "-c", sys.argv[1]], start_new_session=True,
                     stdout=subprocess.PIPE, text=True)
with p.stdout:
    pid = int(p.stdout.readline())
guest.stop_command(p)
try:
    os.kill(pid, 0)
except ProcessLookupError:
    print("reaped")
"""
        child = """
import os, subprocess, sys, time
p = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(20)"],
                     start_new_session=True, stdout=subprocess.DEVNULL)
print(p.pid, flush=True)
time.sleep(20)
"""
        with subprocess.Popen(["sleep", "20"]) as sibling:
            try:
                result = subprocess.run(
                    [sys.executable, "-c", helper, child],
                    check=True,
                    stdout=subprocess.PIPE,
                    text=True,
                    timeout=15,
                    env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1"},
                )
                self.assertEqual(result.stdout.strip(), "reaped")
                self.assertIsNone(sibling.poll())
            finally:
                sibling.kill()
