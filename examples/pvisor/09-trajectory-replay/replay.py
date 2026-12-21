"""Replay recorded Terminus-2 calls in a single guest terminal."""

import argparse
import json
import math
import os
import re
import runpy
import shlex
import subprocess
import time
from pathlib import Path


SHELL = re.compile(r"pvisor-(replay|outer)\[(\d+):(\d+)\]>$")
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
    if re.search(r"(?:^|\n)root@[^:\n]+:[^\n]*#$", text):
        return "shell"
    return prompt_kind(text)


def prompt_kind(text):
    if SHELL.search(text):
        return "shell"
    if text.endswith(HOST_KEY_PROMPTS):
        return "host-key"
    if text.lower().endswith("password:"):
        return "password"
    return None


def sync_turns(trajectory):
    """Map the last call of each turn to its observed terminal state."""
    states = {}
    for step in trajectory["steps"]:
        calls = step.get("tool_calls")
        if calls and calls[-1]["function_name"] == "bash_command":
            kind = recorded_prompt(step)
            if kind:
                states[calls[-1]["tool_call_id"]] = kind
    return states


class PromptMismatch(RuntimeError):
    def __init__(self, expected, terminal):
        super().__init__(f"Expected {expected} prompt, got {prompt_kind(terminal) or 'busy'}")
        self.terminal = terminal


def await_state(kind, previous, budget):
    start = time.monotonic()
    while True:
        text = capture()
        if pane_dead():
            raise RuntimeError(f"Terminal exited while waiting for {kind}")
        current = prompt_kind(text)
        if current == kind and (kind != "shell" or text != previous):
            return text, time.monotonic() - start
        if (kind != "shell" and current == "shell" and text != previous) or (
            time.monotonic() - start >= min(10, budget)
        ):
            raise PromptMismatch(kind, text)
        time.sleep(0.05)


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
    parser.add_argument("--workdir")
    parser.add_argument("--workspace", type=Path, default=Path.cwd())
    parser.add_argument("--output", type=Path)
    args = parser.parse_args()
    workspace = args.workspace.resolve()
    output = (args.output or workspace / "replay.json").resolve()
    trajectory = json.loads((workspace / "trajectory.json").read_text())
    calls = load_calls(trajectory)
    states = sync_turns(trajectory) if args.sync_prompts else {}
    result = {"calls": [], "reward": None}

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
    inner = shlex.join(
        ["env", "PS1=pvisor-replay" + suffix, "/bin/bash", "--noprofile", "--norc", "-i"]
    )
    outer = shlex.quote("pvisor-outer" + suffix)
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
        f"script -q -c {shlex.quote(inner)} /dev/null; "
        f"PS1={outer} exec /bin/bash --noprofile --norc -i",
    )
    try:
        terminal = wait_for_prompt(args.sync_prompts)
        budget = 120.0
        expected_reply = None
        last_confirmation_turn = None
        completed = False
        for call in calls:
            observation = {}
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
                    terminal, elapsed = await_state(kind, terminal if keys else None, budget)
                except PromptMismatch as error:
                    divergence(call_id, kind, error)
                    raise
                budget -= elapsed
                observation = {"prompt": kind, "sync_seconds": elapsed}
                if kind == "shell":
                    expected_reply = None
                    observation["shell_status"] = int(SHELL.search(terminal).group(3))
                else:
                    expected_reply = kind
            else:
                terminal = capture()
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
        if args.calls_only:
            return
        if not completed:
            raise RuntimeError("Replay did not complete the two-call confirmation")
        if "Pattern length: 335" not in result["calls"][-1]["terminal"].splitlines():
            raise RuntimeError("Missing output from the recorded Python tool call")
        # The upstream test is a plain Python function; no online pytest bootstrap is needed.
        verifier = runpy.run_path(str(workspace / "test_outputs.py"))
        verifier["test_regex_matches_dates"]()
        result["reward"] = 1
        save()
    finally:
        if tmux("has-session", "-t", "replay", check=False, capture_output=True).returncode == 0:
            tmux("kill-server")


if __name__ == "__main__":
    main()
