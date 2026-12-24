"""Build a reproducible pVisor validation cohort without executing agent commands."""

import argparse
import csv
import hashlib
import json
import re
import subprocess
from collections import Counter
from pathlib import Path

HERE = Path(__file__).resolve().parent
REVISION = "773748a7c1222e8a642a7059821498e14293562a"
RULES = {
    "search": r"\b(?:rg|grep|find|git grep)\s",
    "edit": r"\b(?:sed -i|apply_patch|git apply|patch\s|write_text\(|write_bytes\(|open\([^\n]*?,\s*['\"]w)",
    "fs": r"\b(?:mv|cp|rm|mkdir|ln|chmod|touch)\s|\.(?:unlink|rename|mkdir|symlink_to)\(",
    "index": r"\bgit (?:add|reset|restore|checkout|stash)\b",
    "tests": r"\b(?:pytest|py\.test|unittest|runtests\.py|tox)\b",
    "pipe": r"(?<!\|)\|(?!\|)",
    "heredoc": r"<<-?\s*['\"]?\w",
    "process": r"\b(?:subprocess\.|multiprocessing\.|xargs\s|timeout \d|os\.fork\()",
    "database": r"\b(?:sqlite3?|django\.db|migrate)\b",
    "temp": r"/tmp/|\b(?:tempfile|mktemp)\b",
}
PATTERNS = {tag: re.compile(pattern) for tag, pattern in RULES.items()}
SUBMIT = re.compile(
    r"(?:cd /testbed && )?echo COMPLETE_TASK_AND_SUBMIT_FINAL_OUTPUT && cat (?:/testbed/|/tmp/)?patch\.txt"
)
DOWNLOAD = re.compile(
    r"\b(?:curl|wget|git\s+(?:clone|fetch|pull)|"
    r"(?:pip[0-9.]*|conda|apt(?:-get)?)\s+(?:-\S+\s+)*(?:install|update|download))\b"
)
EXIT = re.compile(r"(?:Exit code: |<returncode>)(-?\d+)(?:\n|</returncode>|$)")


def classify(data, model, digest):
    """Return metadata and ordered input, or an exclusion reason."""
    info = data["info"]
    instance = data["instance_id"]
    env = info["config"]["environment"]
    image = "docker.io/swebench/sweb.eval.x86_64." + instance.replace("__", "_1776_") + ":latest"
    if (
        data["trajectory_format"] != "mini-swe-agent-1.1"
        or env["image"] != image
        or env["cwd"] != "/testbed"
        or env["interpreter"] != ["bash", "-c"]
        or type(info["resolved"]) is not bool
    ):
        raise ValueError(f"unexpected source metadata: {model}/{instance}")
    if info["exit_status"] != "Submitted":
        return "not_submitted"

    pending = []
    actions = []
    tags = set()
    for turn, message in enumerate(data["messages"]):
        if message["role"] == "assistant":
            if pending:
                return "unpaired"
            calls = message.get("tool_calls") or []
            if len(calls) > 1:
                tags.add("batch")
            for call in calls:
                command = (call.get("arguments") or {}).get("command")
                if (
                    call["function"] != "bash"
                    or call.get("parse_error")
                    or not isinstance(command, str)
                    or not command.strip()
                    or "\0" in command
                ):
                    return "invalid_call"
                pending.append({"turn": turn, "id": call["id"], "command": command})
        elif message["role"] == "tool":
            if not pending or pending[0]["id"] != message["tool_call_id"]:
                return "unpaired"
            match = EXIT.match(message["content"])
            if not match:
                return "no_exit_code"
            actions.append({**pending.pop(0), "exit": int(match[1])})

    if len(pending) != 1 or not SUBMIT.fullmatch(pending[0]["command"].strip()):
        return "nonstandard_submit"
    if not actions:
        return "empty"
    commands = "\n".join(a["command"] for a in actions)
    tags.update(tag for tag, pattern in PATTERNS.items() if pattern.search(commands))
    failures = sum(a["exit"] != 0 for a in actions)
    tags.add("nonzero" if failures else "all_zero")
    if DOWNLOAD.search(commands):
        tags.add("download")
    n = len(actions)
    if any(re.match(r"^\s*[\[{]\S", a["command"]) for a in actions):
        tags.add("fragment")
    if len({a["command"] for a in actions}) * 2 < n:
        tags.add("loop")
    row = dict(
        instance=instance,
        model=model,
        version=info["mini_version"],
        repo=instance.rsplit("-", 1)[0],
        resolved=info["resolved"],
        length="short" if n <= 15 else "medium" if n <= 40 else "long",
        actions=n,
        nonzero=failures,
        tags=" ".join(sorted(tags)),
        sha256=digest,
    )
    return row, dict(environment=env, actions=actions, submit=pending[0])


def sample(rows, size=50):
    """Round-robin length/outcome strata; prefer underrepresented sources and tags."""
    pool = [
        row
        for row in rows
        if not {"download", "fragment", "loop"}.intersection(row["tags"].split())
    ]
    available = Counter(row["repo"] for row in pool)
    chosen = []
    used = set()
    models, repos, tags = Counter(), Counter(), Counter()

    def rank(row):
        labels = row["tags"].split()
        repo = row["repo"]
        return (
            repos[repo] > 0,
            available[repo] if not repos[repo] else 0,
            repos[repo] + models[row["model"]],
            repos[repo],
            -sum(tags[tag] == 0 for tag in labels),
            -sum(tags[tag] < 3 for tag in labels),
            row["sha256"],
        )

    for i in range(size):
        length = ("short", "medium", "long")[i % 3]
        resolved = i % 2 == 0
        candidates = (
            r
            for r in pool
            if r["length"] == length and r["resolved"] == resolved and r["instance"] not in used
        )
        row = min(candidates, key=rank, default=None)
        if row is None:
            raise ValueError(f"exhausted {length}, resolved={resolved} at sample {i + 1}")
        chosen.append(row)
        used.add(row["instance"])
        models[row["model"]] += 1
        repos[row["repo"]] += 1
        tags.update(row["tags"].split())
    return chosen


def write_csv(path, rows):
    with path.open("w", newline="", encoding="utf-8") as stream:
        writer = csv.DictWriter(stream, fieldnames=rows[0], lineterminator="\n")
        writer.writeheader()
        writer.writerows(rows)


def build(source, output):
    tree = subprocess.check_output(
        ["git", "-C", source, "ls-tree", "-r", REVISION, "swebench_verified_raw"], text=True
    )
    rows = []
    rejected = []
    paths = {}
    for line in tree.splitlines():
        metadata, name = line.split("\t")
        _, model, instance, filename = name.split("/")
        path = source / name
        raw = path.read_bytes()
        blob = hashlib.sha1(f"blob {len(raw)}\0".encode() + raw).hexdigest()
        data = json.loads(raw)
        if (
            blob != metadata.split()[-1]
            or data["instance_id"] != instance
            or filename != instance + ".traj.json"
            or data["info"]["docent"]["model_label"] != model
        ):
            raise ValueError(f"source mismatch: {name}")
        result = classify(data, model, hashlib.sha256(raw).hexdigest())
        if isinstance(result, str):
            rejected.append(dict(instance=instance, model=model, reason=result))
        else:
            row, _ = result
            rows.append(row)
            paths[row["sha256"]] = path

    selected = sample(rows)
    output.mkdir(parents=True, exist_ok=True)
    write_csv(output / "classified.csv", rows)
    write_csv(output / "excluded.csv", rejected)
    write_csv(output / "cohort.csv", selected)
    print("classified:", len(rows), "excluded:", dict(Counter(r["reason"] for r in rejected)))
    for tag in ("download", "fragment", "loop"):
        print(tag, sum(tag in r["tags"].split() for r in rows))
    for key in ("repo", "model", "length", "resolved"):
        print(key, dict(Counter(r[key] for r in selected)))
    print("tags", dict(Counter(t for r in selected for t in r["tags"].split())))
    plans = []
    for row in selected:
        raw = paths[row["sha256"]].read_bytes()
        if hashlib.sha256(raw).hexdigest() != row["sha256"]:
            raise ValueError("source changed during extraction")
        _, plan = classify(json.loads(raw), row["model"], row["sha256"])
        plans.append(json.dumps({**row, **plan}))
    (output / "inputs.jsonl").write_text("\n".join(plans) + "\n", encoding="utf-8")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="local dataset Git checkout")
    parser.add_argument("--output", type=Path, default=HERE / ".work" / "verified")
    args = parser.parse_args()
    build(args.source, args.output)
