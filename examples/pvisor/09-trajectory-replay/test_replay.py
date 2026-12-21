"""Prompt synchronization tests. Integration cases need a disposable guest."""

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import replay


class PromptTests(unittest.TestCase):
    def test_wait_for_new_shell_not_previous_prompt(self):
        previous = "pvisor-replay[1:0]>"
        next_prompt = "pvisor-replay[2:7]>"
        with patch.object(replay, "capture", side_effect=[previous, next_prompt]), \
             patch.object(replay, "pane_dead", return_value=False):
            text, _ = replay.await_state("shell", previous, 1)
        self.assertEqual(text, next_prompt)

    def test_timeout_and_dead_pane_do_not_indicate_completion(self):
        for dead, error in [(False, replay.PromptMismatch), (True, RuntimeError)]:
            with self.subTest(dead=dead), patch.object(replay, "capture", return_value="busy"), \
                 patch.object(replay, "pane_dead", return_value=dead), self.assertRaises(error):
                replay.await_state("shell", None, 0)


@unittest.skipUnless(os.getenv("REPLAY_GUEST_TEST") == "1", "requires a disposable guest")
class GuestTests(unittest.TestCase):
    def replay_turns(self, turns):
        with tempfile.TemporaryDirectory() as tmp:
            steps = [
                {
                    "source": "agent", "step_id": index,
                    "tool_calls": [{
                        "tool_call_id": str(index), "function_name": "bash_command",
                        "arguments": {"keystrokes": keys, "duration": 0.01},
                    }],
                    "observation": {"results": [{"content": prompt}]},
                }
                for index, (keys, prompt) in enumerate(turns, 1)
            ]
            trace = {"schema_version": "ATIF-v1.6", "agent": {"name": "terminus-2"}, "steps": steps}
            Path(tmp, "trajectory.json").write_text(json.dumps(trace))
            run = subprocess.run(
                [sys.executable, replay.__file__, "--calls-only", "--sync-prompts"],
                cwd=tmp, capture_output=True, text=True, timeout=20,
            )
            return run, json.loads(Path(tmp, "replay.json").read_text())

    def test_slow_command_status_and_outer_shell(self):
        run, result = self.replay_turns([
            ("sleep 0.3; false\n", "root@modal:/app#"),
            ("exit 7\n", "root@modal:/app#"),
            ("printf 'outer active\\n'\n", "root@modal:/app#"),
        ])
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual([x["shell_status"] for x in result["calls"]], [1, 0, 0])
        self.assertIn("\nouter active\npvisor-outer", result["calls"][-1]["terminal"])

    def test_host_key_reply_not_sent_to_shell(self):
        run, result = self.replay_turns([
            ("echo 'Connection refused'\n", "Please type 'yes', 'no' or the fingerprint:"),
            ("yes\n", "git@localhost's password:"),
        ])
        self.assertNotEqual(run.returncode, 0)
        self.assertEqual(result["divergence"]["expected"], "host-key")
        self.assertNotIn("yes", result["divergence"]["terminal"])

    def test_delayed_interactive_prompt_receives_reply(self):
        prompt = "Please type 'yes', 'no' or the fingerprint:"
        run, result = self.replay_turns([
            (f'sleep 0.2; read -rp "{prompt} " reply; test "$reply" = yes\n', prompt),
            ("yes\n", "root@modal:/app#"),
        ])
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(result["calls"][0]["prompt"], "host-key")
        self.assertEqual(result["calls"][1]["shell_status"], 0)


if __name__ == "__main__":
    unittest.main()
