"""Build offline replay inputs from already downloaded, pinned ATIF files."""

import argparse
import json
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import run
from replay import load_calls, recorded_prompt, sync_turns

ROOT = Path(__file__).resolve().parent


def project(data):
    # The replay engine needs prompt kinds, not recorded terminal contents.
    prompts = {
        "shell": "root@guest:/#",
        "host-key": "(yes/no/[fingerprint])?",
        "password": "Password:",
    }
    steps = []
    for step in data["steps"]:
        if step["source"] != "agent":
            continue
        item = {
            "source": "agent",
            "step_id": step["step_id"],
            "tool_calls": step.get("tool_calls") or [],
        }
        kind = recorded_prompt(step)
        if kind:
            item["observation"] = {"results": [{"content": prompts[kind]}]}
        steps.append(item)
    result = {
        "schema_version": data["schema_version"],
        "agent": {"name": data["agent"]["name"]},
        "steps": steps,
    }
    if load_calls(result) != load_calls(data) or sync_turns(result) != sync_turns(data):
        raise ValueError("Replay calls or synchronization boundaries changed")
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("numbers", nargs="*", type=int, help="Only refresh these numbered tasks")
    args = parser.parse_args()
    paths = sorted(ROOT.glob("[0-9]*/task.json"))
    if args.numbers:
        paths = [ROOT / str(n) / "task.json" for n in args.numbers]
        for path in paths:
            if not path.is_file():
                parser.error(f"unknown task: {path.parent.name}")
    rows = run.inventory()
    for config_path in paths:
        config = json.loads(config_path.read_text())
        if "skip_reason" in config:
            continue
        task = config_path.parent
        directory = task / "trajectories"
        manifest = {}
        for trial in run.trials(task):
            if "image_trial" in config:
                raw = task / "probe.json"
                digest = config["probe_sha256"]
            else:
                raw = directory / trial / "trajectory.json"
                digest = rows[trial]["sha256"]
            if run.sha(raw) != digest:
                raise ValueError(f"Unexpected input: {raw}")
            data = json.loads(raw.read_bytes())
            replay = directory / trial / "replay.json"
            replay.parent.mkdir(parents=True, exist_ok=True)
            if trial == config["trial"]:
                statement = (
                    data.get("description")
                    if "image_trial" in config
                    else (
                        data["steps"][0]["message"]
                        .partition("Task Description:")[2]
                        .partition("Current terminal state:")[0]
                        .strip()
                    )
                )
                if not statement:
                    raise ValueError(f"Missing task description: {trial}")
                (directory / "task.md").write_text(
                    "\n".join(s.rstrip() for s in statement.splitlines()) + "\n"
                )
            projected = project(data)
            run.save(replay, projected)
            manifest[trial] = {
                "source_sha256": digest,
                "sha256": run.sha(replay),
                "calls": len(load_calls(projected)),
            }
        run.save(directory / "manifest.json", manifest)
        if config["trial"] == run.GRADED_TRIAL or "solution_verifier_sha256" in config:
            verifier = task / "test_outputs.py"
            if run.sha(verifier) != config.get("solution_verifier_sha256", run.VERIFIER_SHA):
                raise ValueError(f"Unexpected verifier: {verifier}")
            (directory / "verifier.py.txt").write_bytes(verifier.read_bytes())


if __name__ == "__main__":
    main()
