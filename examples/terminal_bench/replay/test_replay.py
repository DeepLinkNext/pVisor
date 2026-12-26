"""Prompt synchronization tests. Integration cases need a disposable guest."""

import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import corpus
import replay


class CorpusTests(unittest.TestCase):
    def test_skipped_images_are_not_scheduled_or_counted_as_passes(self):
        rows = corpus.inventory()
        blocked = {
            trial
            for trial in rows
            if trial.startswith(("install-windows-3.11__", "db-wal-recovery__"))
        }
        self.assertEqual(len(blocked), 10)
        self.assertEqual({trial for trial, row in rows.items() if row.get("skip_reason")}, blocked)
        with (
            tempfile.TemporaryDirectory() as directory,
            patch.dict(os.environ, WORK_ROOT=directory),
            patch.object(corpus.subprocess, "run") as run,
            patch("builtins.print"),
        ):
            run.return_value.returncode = 0
            for shard in range(corpus.SHARD_COUNT):
                with patch("sys.argv", ["corpus.py", "--shard", str(shard)]):
                    self.assertEqual(corpus.main(), 0)
            scheduled = [Path(call.args[0][2]).name for call in run.call_args_list]
            self.assertCountEqual(scheduled, set(rows) - blocked)
            summaries = Path(directory).glob("*/summary.json")
            self.assertCountEqual(
                [key for path in summaries for key in json.loads(path.read_text())], scheduled
            )
            exclusions = Path(directory).glob("*/excluded.json")
            self.assertCountEqual(
                [key for path in exclusions for key in json.loads(path.read_text())], blocked
            )
            run.reset_mock()
            for trial in blocked:
                with patch("sys.argv", ["corpus.py", "--trial", trial]):
                    self.assertNotEqual(corpus.main(), 0)
            run.assert_not_called()


class PromptTests(unittest.TestCase):
    def test_completion_prompt_only_confirms_the_last_submitted_command(self):
        shell = {"results": [{"content": "root@guest:/#"}]}
        final = {"step_id": 3, "observation": shell}
        trace = {"steps": [final]}
        command = dict(
            tool_call_id="cmd", function_name="bash_command", arguments={"keystrokes": "ls\n"}
        )
        confirm = dict(function_name="mark_task_complete", agent_turn=1, step_id=2)
        done = dict(confirm, agent_turn=2, step_id=3)
        calls = [command, confirm, done]
        self.assertEqual(replay.confirmed_shell(calls, trace), "cmd")
        for invalid in (
            calls[:-1],
            [command, confirm, dict(done, agent_turn=3)],
            [command, confirm, command],
            [dict(command, arguments={"keystrokes": "ls"}), confirm, done],
        ):
            with self.subTest(calls=invalid), self.assertRaises(ValueError):
                replay.confirmed_shell(invalid, trace)
        for step in ({"step_id": 3}, dict(final, step_id=4)):
            with self.subTest(step=step), self.assertRaises(ValueError):
                replay.confirmed_shell(calls, {"steps": [step]})

    def test_recorded_environment_prompt_must_end_the_turn(self):
        for text, expected in [
            ("output\n(.venv) root@modal:/app# \n", "shell"),
            ("(project-3.12) root@host:/tmp/nested dir#", "shell"),
            ("root@modal:/app#", "shell"),
            ("(.venv) root@modal:/app# echo pending", None),
            ("echo (.venv) root@modal:/app#", None),
            ("(.venv) root@modal:/app#\n>", None),
            ("(.venv) root@modal:/app#\nPassword:", "password"),
        ]:
            with self.subTest(text=text):
                step = {"observation": {"results": [{"content": text}]}}
                self.assertEqual(replay.recorded_prompt(step), expected)

    def test_only_standalone_control_tokens_are_keys(self):
        with patch.object(replay, "tmux") as tmux:
            replay.send_keys("C-c")
            tmux.assert_called_once_with("send-keys", "-t", "replay", "--", "C-c")
        for literal in ("C-c C-c C-c C-c", "C-c\n", "echo C-d\n"):
            with self.subTest(literal=literal), patch.object(replay, "tmux") as tmux:
                replay.send_keys(literal)
                tmux.assert_any_call("load-buffer", "-", input=literal, text=True)
                tmux.assert_called_with("paste-buffer", "-d", "-t", "replay")

    def test_wait_for_entire_paste(self):
        before = "pvisor-replay[3:0:4]>"
        target = replay.command_target(before, "echo a\nsleep 1\n", None)
        self.assertEqual(target, ("replay", 6))
        after = "pvisor-replay[5:0:6]>"
        with (
            patch.object(replay, "capture", side_effect=["pvisor-replay[4:0:5]>", after]),
            patch.object(replay, "pane_dead", return_value=False),
        ):
            self.assertEqual(replay.await_state("command", before, 1, target)[0], after)

    def test_held_paste_aborts_if_tmux_does_not_acknowledge(self):
        for ready, reply, error in (
            ([], b"", TimeoutError),
            ([1], b"", RuntimeError),
            ([1], b"unexpected\n", RuntimeError),
        ):
            with (
                self.subTest(reply=reply, ready=ready),
                patch.object(replay, "tmux") as tmux,
                patch.object(replay.subprocess, "Popen") as popen,
                patch.object(replay.select, "select", return_value=(ready, [], [])),
            ):
                client = popen.return_value.__enter__.return_value
                client.poll.return_value = None
                client.stdout.readline.return_value = reply
                with self.assertRaises(error), replay.held_paste("echo hello\n"):
                    self.fail("unconfirmed paste was treated as sent")
                client.kill.assert_called_once_with()
                tmux.assert_called_once_with("load-buffer", "-", input="echo hello\n", text=True)

    def test_heredoc_waits_for_fresh_continuations_without_changing_keys(self):
        keys = "cat > file << 'END'\n  indented\n\nC-c\nEND\n"
        prompts = iter([(1, 1), (2, 1), (2, 2), (3, 3), (4, 4)])
        sent = []

        def capture():
            count, number = next(prompts)
            self.assertEqual(len(sent), count)
            return f"pvisor-replay-more[{number}]>"

        with (
            patch.object(replay, "send_keys", side_effect=sent.append),
            patch.object(replay, "capture", side_effect=capture),
            patch.object(replay, "pane_dead", return_value=False),
            patch.object(replay.time, "sleep"),
        ):
            replay.send_heredoc(keys, "pvisor-replay>")
        self.assertEqual(sent, keys.splitlines(keepends=True))

    def test_paced_heredoc_rejects_ambiguous_or_incomplete_input(self):
        for keys in (
            "echo text\n",
            "cat > file << 'END'\nbody\n",
            "cat > file << 'END'\nEND\nls\nEND\n",
            "cat > file << 'END'\n\tcompletion\nEND\n",
        ):
            with self.subTest(keys=keys), patch.object(replay, "send_keys") as send:
                with self.assertRaises(ValueError):
                    replay.send_heredoc(keys, "pvisor-replay>")
                send.assert_not_called()

    def test_missing_ps2_stops_before_pasting_body_and_preserves_error(self):
        error = "bash: syntax error\npvisor-replay>"
        with (
            patch.object(replay, "send_keys") as send,
            patch.object(replay, "capture", return_value=error),
            patch.object(replay, "pane_dead", return_value=False),
            patch.object(replay.time, "monotonic", side_effect=range(0, 100, 12)),
        ):
            with self.assertRaises(replay.PromptMismatch) as failure:
                replay.send_heredoc("cat > file << 'END'\nbody\nEND\n", "pvisor-replay>")
        send.assert_called_once_with("cat > file << 'END'\n")
        self.assertEqual(failure.exception.terminal, error)

    def test_pending_control_key_and_incomplete_input(self):
        before = "pvisor-replay[1:0:1]>"
        self.assertIsNone(replay.command_target(before, "sleep 30\n", "C-c"))
        self.assertIsNone(replay.command_target(before, "echo partial", None))
        self.assertIsNone(replay.command_target("password:", "answer\n", None))

    def test_wait_for_new_shell_not_previous_prompt(self):
        previous = "pvisor-replay[1:0]>"
        next_prompt = "pvisor-replay[2:7]>"
        with (
            patch.object(replay, "capture", side_effect=[previous, next_prompt]),
            patch.object(replay, "pane_dead", return_value=False),
        ):
            text, _ = replay.await_state("shell", previous, 1)
        self.assertEqual(text, next_prompt)

    def test_timeout_and_dead_pane_do_not_indicate_completion(self):
        for dead, error in [(False, replay.PromptMismatch), (True, RuntimeError)]:
            with (
                self.subTest(dead=dead),
                patch.object(replay, "capture", return_value="busy"),
                patch.object(replay, "pane_dead", return_value=dead),
                self.assertRaises(error),
            ):
                replay.await_state("shell", None, 0)


@unittest.skipUnless(os.getenv("REPLAY_GUEST_TEST") == "1", "requires a disposable guest")
class GuestTests(unittest.TestCase):
    def replay_turns(self, turns, mode="--sync-prompts", *options):
        with tempfile.TemporaryDirectory() as tmp:
            steps = [
                {
                    "source": "agent",
                    "step_id": index,
                    "tool_calls": [
                        {
                            "tool_call_id": str(index),
                            "function_name": "bash_command",
                            "arguments": {"keystrokes": keys, "duration": 0.01},
                        }
                    ],
                    "observation": {"results": [{"content": prompt}]},
                }
                for index, (keys, prompt) in enumerate(turns, 1)
            ]
            trace = {"schema_version": "ATIF-v1.6", "agent": {"name": "terminus-2"}, "steps": steps}
            Path(tmp, "trajectory.json").write_text(json.dumps(trace))
            run = subprocess.run(
                [
                    "/bin/bash",
                    str(Path(replay.__file__).with_name("guest-replay.sh")),
                    "--calls-only",
                    mode,
                    *options,
                ],
                cwd=tmp,
                capture_output=True,
                text=True,
                timeout=20,
            )
            return run, json.loads(Path(tmp, "replay.json").read_text())

    def test_held_paste_outlives_command_and_preserves_failure(self):
        run, result = self.replay_turns(
            [
                (
                    "sleep 0.2; grep -al '[p]visor-paste-complete' /proc/[0-9]*/cmdline "
                    "2>/dev/null; (exit 7)\n",
                    "working",
                ),
                ("echo previous=$?\n", "root@modal:/app#"),
            ],
            "--sync-commands",
            "--hold-paste-client",
            "1",
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        held, following = result["calls"]
        self.assertRegex(held["terminal"], r"(?m)^/proc/\d+/cmdline$")
        self.assertEqual(held["shell_status"], 7)
        self.assertIn("\nprevious=7\n", following["terminal"])

    def test_single_probe_waits_for_exit_without_recorded_prompt(self):
        for status in (0, 7):
            with self.subTest(status=status):
                run, result = self.replay_turns(
                    [(f"sleep 0.2; (exit {status})\n", "")], "--require-probe-exit"
                )
                self.assertEqual(run.returncode == 0, status == 0)
                self.assertEqual(result["calls"][0]["shell_status"], status)

    def test_cleanup_targets_python_worker_not_controller(self):
        run, result = self.replay_turns(
            [
                (
                    "python3 -c 'import time; time.sleep(30)' replay-worker & worker=$!\n",
                    "root@modal:/app#",
                ),
                (
                    "pkill -f '^python3 (.*replay-worker$|.*[/]replay[.]py )'; "
                    'wait "$worker"; echo worker_status=$?\n',
                    "root@modal:/app#",
                ),
                ("echo resumed\n", "root@modal:/app#"),
            ]
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn("\nworker_status=143\n", result["calls"][1]["terminal"])
        self.assertIn("\nresumed\n", result["calls"][2]["terminal"])

    def test_command_mode_waits_when_recording_ends_busy(self):
        run, result = self.replay_turns(
            [
                ("# slow job\nsleep 0.3; false\n", "working"),
                ("echo previous=$?\n", "root@modal:/app#"),
                ("cat <<'END'\nfirst\n", "more"),
                ("last\nEND\n", "root@modal:/app#"),
                ("exit\n", "root@modal:/app#"),
            ],
            "--sync-commands",
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        calls = result["calls"]
        self.assertEqual(calls[0]["shell_status"], 1)
        self.assertIn("\nprevious=1\n", calls[1]["terminal"])
        self.assertEqual(calls[2]["prompt"], "continuation")
        self.assertNotIn("shell_status", calls[2])
        self.assertIn("\nfirst\nlast\n", calls[3]["terminal"])
        self.assertIn("pvisor-outer[", calls[4]["terminal"])

    def test_environment_prompt_waits_for_command_exit(self):
        run, result = self.replay_turns(
            [
                ('PS1="(.venv) $PS1"; sleep 0.3; false\n', "(.venv) root@modal:/app#"),
                ("echo previous=$?\n", "(.venv) root@modal:/app#"),
            ]
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual([c["shell_status"] for c in result["calls"]], [1, 0])
        self.assertIn("\nprevious=1\n", result["calls"][1]["terminal"])

    def test_command_mode_does_not_block_interrupt(self):
        run, result = self.replay_turns(
            [
                ("sleep 30\n", "busy"),
                ("C-c", "root@modal:/app#"),
                ("echo resumed\n", "root@modal:/app#"),
            ],
            "--sync-commands",
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn("\nresumed\n", result["calls"][-1]["terminal"])

    def test_literal_control_sequence_does_not_cancel_continuation(self):
        run, result = self.replay_turns(
            [
                ("echo 'unfinished\n", "more"),
                ("C-c C-c C-c C-c", "more"),
                ("echo still-quoted\n", "more"),
                ("C-c", "root@modal:/app#"),
                ("echo resumed\n", "root@modal:/app#"),
            ],
            "--sync-commands",
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        calls = result["calls"]
        self.assertIn("C-c C-c C-c C-cecho still-quoted", calls[2]["terminal"])
        self.assertIn("\nresumed\n", calls[-1]["terminal"])

    def test_foreground_input_after_last_recorded_shell(self):
        run, result = self.replay_turns(
            [
                ("echo ready\n", "root@modal:/app#"),
                ("read reply; echo received=$reply\n", "waiting"),
                ("answer\n", "received=answer"),
            ],
            "--sync-commands",
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(result["command_sync_through"], 1)
        self.assertTrue(result["calls"][1]["dispatch_only"])
        self.assertTrue(result["calls"][2]["dispatch_only"])
        self.assertNotIn("shell_status", result["calls"][2])

    def test_slow_command_status_and_outer_shell(self):
        run, result = self.replay_turns(
            [
                ("sleep 0.3; false\n", "root@modal:/app#"),
                ("exit 7\n", "root@modal:/app#"),
                ("printf 'outer active\\n'\n", "root@modal:/app#"),
            ]
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual([x["shell_status"] for x in result["calls"]], [1, 0, 0])
        self.assertIn("\nouter active\npvisor-outer", result["calls"][-1]["terminal"])

    def test_host_key_reply_not_sent_to_shell(self):
        run, result = self.replay_turns(
            [
                ("echo 'Connection refused'\n", "Please type 'yes', 'no' or the fingerprint:"),
                ("yes\n", "git@localhost's password:"),
            ]
        )
        self.assertNotEqual(run.returncode, 0)
        self.assertEqual(result["divergence"]["expected"], "host-key")
        self.assertNotIn("yes", result["divergence"]["terminal"])

    def test_delayed_interactive_prompt_receives_reply(self):
        prompt = "Please type 'yes', 'no' or the fingerprint:"
        run, result = self.replay_turns(
            [
                (f'sleep 0.2; read -rp "{prompt} " reply; test "$reply" = yes\n', prompt),
                ("yes\n", "root@modal:/app#"),
            ]
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertEqual(result["calls"][0]["prompt"], "host-key")
        self.assertEqual(result["calls"][1]["shell_status"], 0)


if __name__ == "__main__":
    unittest.main()
