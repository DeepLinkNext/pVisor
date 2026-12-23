"""Replay recorded Terminus-2 calls in a single guest terminal."""

import argparse
import json
import math
import os
import re
import shlex
import subprocess
import sys
import time
from pathlib import Path

SHELL = re.compile(r"pvisor-(replay|outer)\[(\d+):(\d+)(?::(\d+))?\]>$")
CONTINUATION = re.compile(r"pvisor-(replay|outer)-more\[(\d+)\]>$")
COMMAND_BUDGET = 600
PROMPT_BUDGET = 120
HOST_KEY_PROMPTS = ("Please type 'yes', 'no' or the fingerprint:", "(yes/no/[fingerprint])?")
CONTROL_KEYS = {"C-c", "C-d", "C-z"}


def recorded_prompt(step):
    results = (step.get("observation") or {}).get("results") or []
    if not results:
        return None
    text = results[-1].get("content")
    if not isinstance(text, str):
        return None
    text = text.rstrip()
    if re.search(r"(?:^|\n)(?:\([^()\r\n]+\) )?root@[^:\n]+:[^\n]*#$", text):
        return "shell"
    return prompt_kind(text)


def prompt_kind(text):
    if SHELL.search(text):
        return "shell"
    if CONTINUATION.search(text):
        return "continuation"
    if text.endswith(HOST_KEY_PROMPTS):
        return "host-key"
    if text.lower().endswith("password:"):
        return "password"
    return None


def sync_turns(trajectory, *, include_confirmation=False):
    """Map the last call of each turn to its observed terminal state."""
    states = {}
    last_input = None
    for step in trajectory["steps"]:
        calls = step.get("tool_calls")
        if not calls:
            continue
        for call in calls:
            if call["function_name"] == "bash_command":
                last_input = call["tool_call_id"]
        kind = recorded_prompt(step)
        if calls[-1]["function_name"] == "bash_command" and kind:
            states[last_input] = kind
        elif include_confirmation and kind == "shell" and last_input:
            # Completion handshakes send no keys. Never overwrite an interactive prompt.
            states.setdefault(last_input, kind)
    return states


class PromptMismatch(RuntimeError):
    def __init__(self, expected, terminal):
        super().__init__(f"Expected {expected} prompt, got {prompt_kind(terminal) or 'busy'}")
        self.terminal = terminal


def prompt_position(text):
    match = SHELL.search(text) or CONTINUATION.search(text)
    if match and match.groups()[-1]:
        return match.group(1), int(match.groups()[-1])
    return None


def command_target(previous, keys, next_keys):
    """Bash emits one primary or continuation prompt per submitted input line."""
    if not keys.endswith(("\n", "\r")) or next_keys in CONTROL_KEYS:
        return None
    position = prompt_position(previous)
    if position is None:
        return None
    label, number = position
    return label, number + keys.count("\n") + keys.count("\r")


def last_shell_boundary(calls, states):
    # Without a later recorded shell, the remaining keys may belong to the
    # foreground program itself. Waiting for Bash would withhold that input.
    return max(
        (i for i, call in enumerate(calls) if states.get(call["tool_call_id"]) == "shell"),
        default=-1,
    )


def final_shell_call(calls, trajectory):
    call = next((c for c in reversed(calls) if c["function_name"] == "bash_command"), None)
    if (
        not call
        or sync_turns(trajectory).get(call["tool_call_id"]) != "shell"
        or not call["arguments"]["keystrokes"].endswith("\n")
    ):
        raise ValueError("Expected a final submitted Bash batch with a recorded shell prompt")
    return call["tool_call_id"]


def unique_command_echo(calls, keys):
    line = keys[:-1]
    if not line.strip() or not line.isprintable():
        return None
    if sum(c["arguments"].get("keystrokes", "").splitlines().count(line) for c in calls) != 1:
        return None
    return line


def echo_target(text, echo):
    # A queued paste can echo before Readline receives it.
    for line in reversed(text.splitlines()):
        before, separator, after = line.rpartition(" " + echo)
        if separator and not after and SHELL.search(before):
            return command_target(before, echo + "\n", None)
    return None


def await_state(kind, previous, budget, target=None, echo=None):
    start = time.monotonic()
    delay = 0.05
    limit = min(300 if target is not None else 10, budget)
    old_echo = echo_target(previous, echo) if echo else None
    accepted = ("shell", "continuation") if kind == "command" else (kind,)
    while True:
        text = capture()
        if pane_dead():
            raise RuntimeError(f"Terminal exited while waiting for {kind}")
        current = prompt_kind(text)
        if echo is not None:
            expected = echo_target(text, echo)
            ready = (
                expected is not None and expected != old_echo and prompt_position(text) == expected
            )
        elif target is not None:
            position = prompt_position(text)
            ready = position is not None and (position[0] != target[0] or position[1] >= target[1])
        else:
            ready = kind != "shell" or text != previous
        if ready and current in accepted:
            return text, time.monotonic() - start
        if (kind in ("host-key", "password") and current == "shell" and text != previous) or (
            time.monotonic() - start >= limit
        ):
            raise PromptMismatch(kind, text)
        time.sleep(delay)
        if target is not None:
            delay = min(0.5, delay * 2)


def load_calls(trajectory):
    if trajectory["schema_version"] != "ATIF-v1.6" or trajectory["agent"]["name"] != "terminus-2":
        raise ValueError("Expected a Terminus-2 ATIF-v1.6 trajectory")
    if any(step.get("tool_calls") and step["source"] != "agent" for step in trajectory["steps"]):
        raise ValueError("Tool calls must belong to agent turns")
    calls = [
        {"step_id": step["step_id"], "agent_turn": turn, **call}
        for turn, step in enumerate(
            step for step in trajectory["steps"] if step["source"] == "agent"
        )
        for call in step.get("tool_calls") or []
    ]
    ids = [call["tool_call_id"] for call in calls]
    if not calls or len(set(ids)) != len(ids):
        raise ValueError("Expected a nonempty sequence of distinct tool calls")
    for call in calls:
        name, args = call["function_name"], call["arguments"]
        if name == "bash_command":
            if set(args) == {"keystrokes", "duration"}:
                keys, duration = args["keystrokes"], args["duration"]
                if (
                    isinstance(keys, str)
                    and "\0" not in keys
                    and type(duration) in (int, float)
                    and math.isfinite(duration)
                    and 0 <= duration <= 60
                ):
                    continue
        elif name == "mark_task_complete" and args == {}:
            continue
        raise ValueError(f"Unsupported tool or arguments: {call['tool_call_id']}")
    return calls


def tmux(*args, check=True, **kwargs):
    # Directory-backed rootfs paths report host ownership; use a guest-only socket.
    return subprocess.run(
        ["tmux", "-S", "/tmp/pvisor-trajectory-replay.sock", *args],
        check=check,
        timeout=10,
        env={**os.environ, "SHELL": "/bin/bash"},
        **kwargs,
    )


def capture():
    return tmux(
        "capture-pane",
        "-p",
        "-J",
        "-S",
        "-100",
        "-t",
        "replay",
        stdout=subprocess.PIPE,
        text=True,
        errors="replace",
    ).stdout.rstrip()[-8192:]


def send_keys(keys):
    if keys in CONTROL_KEYS:
        tmux("send-keys", "-t", "replay", "--", keys)
    elif keys:
        tmux("load-buffer", "-", input=keys, text=True)
        tmux("paste-buffer", "-d", "-t", "replay")


def send_heredoc(keys, previous):
    """Keep the next line out of the PTY until Readline displays a fresh PS2."""
    lines = keys.splitlines(keepends=True)
    header = re.fullmatch(r"cat > [\w./-]+ << '(\w+)'\n", lines[0]) if lines else None
    if (
        not header
        or lines[-1] != header[1] + "\n"
        or lines[-1] in lines[1:-1]
        or any(not line.endswith("\n") or not line[:-1].isprintable() for line in lines)
    ):
        raise ValueError("Expected one complete quoted cat heredoc")
    if previous.split("\n")[-1] != "pvisor-replay>" and not SHELL.search(previous):
        raise PromptMismatch("shell", previous)
    deadline = time.monotonic() + PROMPT_BUDGET
    for line in lines[:-1]:
        if time.monotonic() >= deadline:
            raise PromptMismatch("continuation", previous)
        target = command_target(previous, line, None)
        send_keys(line)
        previous, _ = await_state("continuation", previous, deadline - time.monotonic(), target)
    send_keys(lines[-1])


def pane_dead():
    result = tmux(
        "display-message",
        "-p",
        "-t",
        "replay",
        "#{pane_dead}",
        capture_output=True,
        text=True,
    )
    return result.stdout.strip() == "1"


def wait_for_prompt(sync=False):
    deadline = time.monotonic() + 10
    while True:
        terminal = capture()
        if pane_dead():
            raise RuntimeError(f"Guest shell exited during startup:\n{terminal}")
        if (sync and SHELL.search(terminal)) or (not sync and terminal.endswith("pvisor-replay>")):
            return terminal
        if time.monotonic() >= deadline:
            raise TimeoutError(f"Guest terminal did not become ready:\n{terminal}")
        time.sleep(0.05)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--calls-only", action="store_true")
    parser.add_argument("--sync-prompts", action="store_true")
    parser.add_argument(
        "--sync-final-shell",
        action="store_true",
        help="Check only the last recorded Bash submission before teardown or confirmation",
    )
    parser.add_argument(
        "--pace-heredoc", metavar="CALL_ID", help="Wait for PS2 between heredoc lines"
    )
    parser.add_argument(
        "--require-probe-exit",
        action="store_true",
        help="Require a fresh successful shell prompt for a single local probe",
    )
    parser.add_argument(
        "--sync-commands",
        action="store_true",
        help="Pace Bash batches up to the last recorded shell prompt",
    )
    parser.add_argument("--workdir")
    parser.add_argument("--workspace", type=Path, default=Path.cwd())
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    if args.require_probe_exit:
        args.sync_commands = True
    if args.sync_commands:
        args.sync_prompts = True
    if args.sync_final_shell and args.sync_prompts:
        parser.error("--sync-final-shell is a separate synchronization mode")
    workspace = args.workspace.resolve()
    output = (args.output or workspace / "replay.json").resolve()
    trajectory = json.loads((workspace / "trajectory.json").read_text())
    calls = load_calls(trajectory)
    if args.pace_heredoc and not any(
        c["tool_call_id"] == args.pace_heredoc and c["function_name"] == "bash_command"
        for c in calls
    ):
        raise ValueError("Unknown heredoc call")
    states = (
        sync_turns(trajectory, include_confirmation=args.sync_commands) if args.sync_prompts else {}
    )
    if args.sync_final_shell:
        states[final_shell_call(calls, trajectory)] = "shell"
    if args.require_probe_exit:
        if len(calls) != 1 or calls[0]["function_name"] != "bash_command":
            raise ValueError("Expected a single shell probe")
        states[calls[0]["tool_call_id"]] = "shell"
    result = {"calls": []}
    if args.sync_commands:
        boundary = last_shell_boundary(calls, states)
        result["command_sync_through"] = boundary + 1

    def save():
        output.write_text(json.dumps(result, indent=2) + "\n")

    def divergence(call_id, expected, error):
        result["divergence"] = {
            "tool_call_id": call_id,
            "expected": expected,
            "reason": str(error),
            "terminal": error.terminal,
        }
        save()

    if args.workdir:
        os.chdir(args.workdir)
    if not args.calls_only and any(os.path.lexists(name) for name in ("regex.txt", "test.py")):
        raise RuntimeError("Replay requires a pristine task workspace")
    save()
    suffix = r"[\#:$?]> " if args.sync_prompts else "> "
    numbered = args.sync_commands or args.sync_final_shell
    if numbered:
        # Counting PS2 as well prevents accepting a prompt mid-paste or inside a heredoc.
        suffix = r"[\#:$?:$((++__pvisor_line))]> "

    def shell(label):
        env = ["env", "PS1=pvisor-" + label + suffix]
        if numbered or args.pace_heredoc:
            env.append("PS2=pvisor-" + label + "-more[$((++__pvisor_line))]> ")
        return shlex.join([*env, "/bin/bash", "--noprofile", "--norc", "-i"])

    tmux(
        "-f",
        "/dev/null",
        "set-option",
        "-g",
        "remain-on-exit",
        "on",
        ";",
        "new-session",
        "-d",
        "-s",
        "replay",
        "-c",
        os.getcwd(),
        "-x",
        "160",
        "-y",
        "40",
        # The source recording has an inner PTY shell and an outer fallback shell.
        f"script -q -c {shlex.quote(shell('replay'))} /dev/null; exec {shell('outer')}",
    )
    try:
        terminal = wait_for_prompt(args.sync_prompts or args.sync_final_shell)
        budget = COMMAND_BUDGET if args.sync_commands else PROMPT_BUDGET
        expected_reply = None
        last_confirmation_turn = None
        completed = False
        for index, call in enumerate(calls):
            observation = {}
            target = None
            echo = None
            call_id = call["tool_call_id"]
            kind = states.get(call_id)
            name, arguments = call["function_name"], call["arguments"]
            if completed:
                raise ValueError("Tool call after completion")
            if name == "bash_command":
                if pane_dead():
                    raise RuntimeError(
                        f"Guest terminal exited before {call['tool_call_id']}:\n{capture()}"
                    )
                last_confirmation_turn = None
                keys = arguments["keystrokes"]
                if keys:
                    if expected_reply and keys not in CONTROL_KEYS:
                        live = capture()
                        if prompt_kind(live) != expected_reply:
                            error = PromptMismatch(expected_reply, live)
                            divergence(call_id, expected_reply, error)
                            raise error
                    expected_reply = None
                if args.sync_commands and index <= boundary and kind in (None, "shell"):
                    following = calls[index + 1] if index + 1 < len(calls) else None
                    next_keys = following["arguments"].get("keystrokes") if following else None
                    target = command_target(terminal, keys, next_keys)
                    if target is not None:
                        kind = kind or "command"
                if args.sync_final_shell and kind:
                    echo = unique_command_echo(calls, keys)
                    if not echo and prompt_kind(terminal) == "shell":
                        target = command_target(terminal, keys, None)
                if call_id == args.pace_heredoc:
                    try:
                        send_heredoc(keys, terminal)
                    except PromptMismatch as error:
                        divergence(call_id, "heredoc", error)
                        raise
                else:
                    send_keys(keys)
                time.sleep(arguments["duration"])
                outcome = "executed" if keys else "waited"
            else:
                turn = call["agent_turn"]
                completed = last_confirmation_turn == turn - 1
                last_confirmation_turn = turn
                outcome = "completed" if completed else "confirmation_requested"
            if kind:
                try:
                    if args.sync_final_shell and not (target or echo):
                        raise PromptMismatch("final shell boundary", terminal)
                    terminal, elapsed = await_state(
                        kind,
                        terminal if keys else None,
                        10 if args.sync_final_shell else budget,
                        target,
                        echo,
                    )
                    if args.sync_final_shell and target and prompt_position(terminal) != target:
                        raise PromptMismatch(f"shell at {target}", terminal)
                except PromptMismatch as error:
                    divergence(call_id, kind, error)
                    raise
                budget -= elapsed
                if kind == "command":
                    kind = prompt_kind(terminal)
                observation = {"prompt": kind, "sync_seconds": elapsed}
                if args.sync_final_shell:
                    observation["final_shell_check"] = "command_echo" if echo else "line_count"
                if kind == "shell":
                    expected_reply = None
                    observation["shell_status"] = int(SHELL.search(terminal).group(3))
                elif kind in ("host-key", "password"):
                    expected_reply = kind
            else:
                terminal = capture()
                if args.sync_commands and name == "bash_command" and keys:
                    observation["dispatch_only"] = True
            dead = pane_dead()
            result["calls"].append(
                {
                    "step_id": call["step_id"],
                    "tool_call_id": call["tool_call_id"],
                    "function_name": name,
                    "outcome": outcome,
                    "terminal": terminal,
                    "pane_dead": dead,
                    **observation,
                }
            )
            save()
        if args.require_probe_exit and result["calls"][-1].get("shell_status") != 0:
            raise RuntimeError("Local probe returned a nonzero shell status")
        if args.calls_only:
            return
        if not completed:
            raise RuntimeError("Replay did not complete the two-call confirmation")
        if "Pattern length: 335" not in result["calls"][-1]["terminal"].splitlines():
            raise RuntimeError("Missing output from the recorded Python tool call")
        if not Path("regex.txt").is_file() or not Path("regex.txt").stat().st_size:
            raise RuntimeError("Missing regex.txt from the smoke replay")
    finally:
        if tmux("has-session", "-t", "replay", check=False, capture_output=True).returncode == 0:
            tmux("kill-server")


if __name__ == "__main__":
    if sys.platform == "linux":
        # Unlike pkill -f, plain pkill matches the kernel thread name, not argv[0].
        import ctypes

        PR_SET_NAME = 15
        libc = ctypes.CDLL(None, use_errno=True)
        if libc.prctl(PR_SET_NAME, b"pvisor-replay", 0, 0, 0) != 0:
            raise OSError(ctypes.get_errno(), "cannot name the replay controller")
    main()
