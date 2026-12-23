"""Prompt synchronization tests. Integration cases need a disposable guest."""

import json
import os
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import replay


def trajectory(turns, duration=0.01):
    steps = []
    for index, (keys, prompt) in enumerate(turns, 1):
        call = {
            "tool_call_id": str(index),
            "function_name": "bash_command" if keys is not None else "mark_task_complete",
            "arguments": {"keystrokes": keys, "duration": duration} if keys is not None else {},
        }
        steps.append(
            {
                "source": "agent",
                "step_id": index,
                "tool_calls": [call],
                "observation": {"results": [{"content": prompt}]},
            }
        )
    return {"schema_version": "ATIF-v1.6", "agent": {"name": "terminus-2"}, "steps": steps}


class FinalShellTests(unittest.TestCase):
    def run_trace(self, batches, captures, *, mode=True, mismatch=False):
        argv = ["replay.py", "--calls-only"]
        initial = "pvisor-replay[1:0:1]>" if mode else "pvisor-replay>"
        if mode:
            argv.append("--sync-final-shell")
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch("sys.argv", argv),
            patch.object(replay, "tmux"),
            patch.object(replay, "pane_dead", return_value=False),
            patch.object(replay, "capture", side_effect=[initial, *captures]),
            patch.object(replay, "send_keys") as send,
            patch.object(replay.time, "sleep") as sleep,
        ):
            argv.extend(["--workspace", tmp])
            Path(tmp, "trajectory.json").write_text(json.dumps(trajectory(batches, 0.1)))
            if mismatch:
                with self.assertRaises(replay.PromptMismatch):
                    replay.main()
            else:
                replay.main()
            self.assertEqual(
                [c.args[0] for c in send.call_args_list],
                [keys for keys, _ in batches if keys is not None],
            )
            result = json.loads(Path(tmp, "replay.json").read_text())
            return result, [c.args[0] for c in sleep.call_args_list]

    def test_final_heredoc_waits_past_old_prompt_and_delimiter(self):
        result, delays = self.run_trace(
            [("cat > file << 'EOF'\nbody\nEOF\n", "root@guest:/#")],
            ["pvisor-replay[1:0:1]>", "pvisor-replay-more[3]> EOF", "pvisor-replay[2:0:4]>"],
        )
        self.assertEqual(delays, [0.1, 0.05, 0.1])
        self.assertEqual(result["calls"][0]["final_shell_check"], "line_count")
        self.assertEqual(result["calls"][0]["shell_status"], 0)

    def test_queued_command_must_return_before_confirmation(self):
        pending = "pvisor-replay[1:0:1]> sleep 1\ncat result"
        done = "pvisor-replay[2:0:2]> cat result\nerror\npvisor-replay[3:1:3]>"
        result, delays = self.run_trace(
            [
                ("sleep 1\n", "root@guest:/#"),
                ("cat result\n", "root@guest:/#"),
                (None, ""),
                (None, "root@guest:/#"),
            ],
            [pending, pending + "\npvisor-replay[2:0:2]>", done, done, done],
        )
        self.assertEqual(delays, [0.1, 0.1, 0.05])
        first, last, request, confirmation = result["calls"]
        self.assertNotIn("sync_seconds", first)
        self.assertEqual(last["final_shell_check"], "command_echo")
        self.assertEqual(last["shell_status"], 1)
        self.assertEqual(last["terminal"], done)
        self.assertEqual(request["outcome"], "confirmation_requested")
        self.assertEqual(confirmation["outcome"], "completed")

    def test_no_shell_inference_from_confirmation_or_vim(self):
        for keys, prompt in [(":w\n", "-- INSERT --"), ("vim", "root@guest:/#"), ("", "")]:
            with self.subTest(keys=keys), self.assertRaises(ValueError):
                self.run_trace([(keys, prompt), (None, "root@guest:/#")], [])

    def test_default_replay_keeps_dispatch_timing(self):
        result, delays = self.run_trace([("vim\n", "root@guest:/#")], ["busy"], mode=False)
        self.assertEqual(delays, [0.1])
        self.assertNotIn("sync_seconds", result["calls"][0])

    def test_old_echo_in_scrollback_is_not_a_fresh_shell(self):
        old = "pvisor-replay[1:0:1]> cat result\npvisor-replay[2:0:2]>"
        with (
            patch.object(replay, "capture", return_value="new output\n" + old),
            patch.object(replay, "pane_dead", return_value=False),
            self.assertRaises(replay.PromptMismatch),
        ):
            replay.await_state("shell", old, 0, echo="cat result")

    def test_repeated_input_without_a_live_boundary_reports_divergence(self):
        result, delays = self.run_trace(
            [("echo same\n", "busy"), ("echo same\n", "root@guest:/#")],
            ["busy"],
            mismatch=True,
        )
        self.assertEqual(delays, [0.1, 0.1])
        self.assertEqual(result["divergence"]["tool_call_id"], "2")
        self.assertEqual(result["divergence"]["terminal"], "busy")

    def test_outer_shell_cannot_complete_inner_heredoc(self):
        result, _ = self.run_trace(
            [("cat <<END\nEND\n", "root@guest:/#")],
            ["pvisor-outer[1:0:1]>"],
            mismatch=True,
        )
        self.assertEqual(result["divergence"]["terminal"], "pvisor-outer[1:0:1]>")


class PromptTests(unittest.TestCase):
    def test_completion_observation_belongs_to_last_input(self):
        command = {"tool_call_id": "cmd", "function_name": "bash_command"}
        mark = {"tool_call_id": "done", "function_name": "mark_task_complete"}
        shell = {"results": [{"content": "root@guest:/#"}]}
        first = {"tool_calls": [command]}
        last = {"tool_calls": [mark]}
        trajectory = {"steps": [first, last]}
        self.assertEqual(replay.sync_turns(trajectory), {})
        last["observation"] = shell
        self.assertEqual(replay.sync_turns(trajectory), {})
        self.assertEqual(replay.sync_turns(trajectory, include_confirmation=True), {"cmd": "shell"})
        first["observation"] = {"results": [{"content": "Password:"}]}
        self.assertEqual(
            replay.sync_turns(trajectory, include_confirmation=True), {"cmd": "password"}
        )
        self.assertEqual(
            replay.sync_turns(
                {"steps": [{"tool_calls": [command, mark], "observation": shell}]},
                include_confirmation=True,
            ),
            {"cmd": "shell"},
        )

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
    def replay_turns(self, turns, mode="--sync-prompts"):
        with tempfile.TemporaryDirectory() as tmp:
            Path(tmp, "trajectory.json").write_text(json.dumps(trajectory(turns)))
            run = subprocess.run(
                [
                    "/bin/bash",
                    str(Path(replay.__file__).with_name("guest-replay.sh")),
                    "--calls-only",
                    mode,
                ],
                cwd=tmp,
                capture_output=True,
                text=True,
                timeout=20,
            )
            return run, json.loads(Path(tmp, "replay.json").read_text())

    def test_single_probe_waits_for_exit_without_recorded_prompt(self):
        for status in (0, 7):
            with self.subTest(status=status):
                run, result = self.replay_turns(
                    [(f"sleep 0.2; (exit {status})\n", "")], "--require-probe-exit"
                )
                self.assertEqual(run.returncode == 0, status == 0)
                self.assertEqual(result["calls"][0]["shell_status"], status)

    def test_final_shell_waits_for_queued_input_only(self):
        run, result = self.replay_turns(
            [
                ("sleep 0.3\n", "root@guest:/#"),
                ("echo finished\n", "root@guest:/#"),
                (None, ""),
                (None, ""),
            ],
            "--sync-final-shell",
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertNotIn("sync_seconds", result["calls"][0])
        self.assertIn("\nfinished\n", result["calls"][1]["terminal"])
        self.assertEqual(result["calls"][-1]["outcome"], "completed")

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

    def test_cleanup_by_process_name_keeps_controller_alive(self):
        run, result = self.replay_turns(
            [
                ("python3 -c 'import time; time.sleep(30)' & worker=$!\n", "root@guest:/#"),
                ('pkill -9 -P "$$" python || true\n', "root@guest:/#"),
                ("pgrep -x pvisor-replay && echo controller_named\n", "root@guest:/#"),
                ('wait "$worker"; echo worker_status=$?\n', "root@guest:/#"),
            ]
        )
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn("\ncontroller_named\n", result["calls"][-1]["terminal"])
        self.assertIn("\nworker_status=137\n", result["calls"][-1]["terminal"])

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
