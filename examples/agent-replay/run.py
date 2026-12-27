"""Run a pinned agent-trace sample or verify saved evidence offline."""

import argparse
import csv
import hashlib
import json
import os
import re
import secrets
import subprocess
import sys
import tempfile
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
BACKENDS = ("docker", "linux-fw")
MIN_AVAILABLE_MIB = 6144
with (HERE / "catalog.csv").open(encoding="utf-8") as stream:
    ROWS = dict(enumerate(csv.DictReader(stream), 1))


def available_mib():
    with open("/proc/meminfo", encoding="utf-8") as stream:
        for line in stream:
            if line.startswith("MemAvailable:"):
                return int(line.split()[1]) // 1024
    return 0


def wait_for_memory():
    while True:
        free = available_mib()
        if free >= MIN_AVAILABLE_MIB:
            return free
        print(f"wait-memory available={free}MiB", flush=True)
        time.sleep(5)


def inputs(task):
    number = int(task.name)
    row = ROWS[number]
    config = json.loads((task / "task.json").read_bytes())
    raw = (task / "replay.json").read_bytes()
    replay = json.loads(raw)
    source = (task / config["source"]).read_bytes()
    if (
        config["number"] != number
        or config["id"] != row["id"]
        or config["instance"] != row["instance"]
        or config["collection"] != row["collection"]
        or not re.fullmatch(r"docker\.io/.+@sha256:[0-9a-f]{64}", config["image"])
        or hashlib.sha256(raw).hexdigest() != config["replay_sha256"]
        or hashlib.sha256(source).hexdigest() != config["source_sha256"]
        or replay["id"] != config["id"]
        or replay["cwd"] != config["cwd"]
        or len(replay["actions"]) != int(row["actions"])
        or len(replay["actions"]) != config["actions"]
    ):
        raise ValueError(f"input mismatch: {task}")
    return config, replay


def evidence(log, replay):
    expected = [a["id"] for a in replay["actions"]] + ["git-diff"]
    events = [
        json.loads(line[5:], strict=False)
        for line in log.read_bytes().splitlines()
        if line.startswith(b"STEP:")
    ]
    if [event["id"] for event in events] != expected:
        raise ValueError(f"missing or out-of-order events: {log}")
    for event in events:
        if type(event["exit"]) is not int or not re.fullmatch("[0-9a-f]{64}", event["sha256"]):
            raise ValueError(f"invalid result: {log}")
    if events[-1]["exit"]:
        raise ValueError(f"git diff failed: {log}")
    return events


def compare(reference, events):
    def first(field):
        return next(
            (
                i
                for i, (a, b) in enumerate(zip(reference, events, strict=True), 1)
                if a[field] != b[field]
            ),
            None,
        )

    return dict(
        first_exit_difference=first("exit"),
        first_output_difference=first("sha256"),
        diff_equal=reference[-1]["sha256"] == events[-1]["sha256"],
        exit_equal=[s["exit"] for s in reference] == [s["exit"] for s in events],
    )


def verify(record, config, replay, strict=False):
    summary = json.loads((record / "summary.json").read_bytes())
    if (
        summary["config"] != config
        or summary["selection"] != "all"
        or set(summary["runs"]) != set(BACKENDS)
    ):
        raise ValueError("not a two-backend record for this task")
    results = {}
    for backend in BACKENDS:
        if summary["runs"][backend]["exit"] != 0:
            raise ValueError(f"{backend} failed: {record}")
        results[backend] = evidence(record / f"{backend}.log", replay)
    checks = {b: compare(results["docker"], results[b]) for b in BACKENDS[1:]}
    consistent = all(
        c["first_exit_difference"] is None
        and c["diff_equal"]
        and c["exit_equal"]
        and (not strict or c["first_output_difference"] is None)
        for c in checks.values()
    )
    return dict(consistent=consistent, checks=checks, official="not evaluated", record=str(record))


def write_plan_inputs(folder, replay, guest):
    folder = Path(folder)
    steps = folder / "steps"
    steps.mkdir()
    (folder / "cwd").write_text(replay["cwd"], encoding="utf-8")
    (folder / "timeout").write_text(str(replay.get("timeout", 90)), encoding="utf-8")
    (folder / "count").write_text(str(len(replay["actions"])), encoding="utf-8")
    (folder / "guest.sh").write_bytes(guest)
    for index, action in enumerate(replay["actions"], 1):
        prefix = steps / f"{index:03d}"
        Path(str(prefix) + ".id").write_text(str(action["id"]), encoding="utf-8")
        Path(str(prefix) + ".kind").write_text(action["kind"], encoding="utf-8")
        Path(str(prefix) + ".command").write_text(action.get("command", ""), encoding="utf-8")
        Path(str(prefix) + ".path").write_text(action.get("path", ""), encoding="utf-8")
        Path(str(prefix) + ".old").write_text(action.get("old", ""), encoding="utf-8")
        Path(str(prefix) + ".new").write_text(action.get("new", ""), encoding="utf-8")
        Path(str(prefix) + ".replace_all").write_text(
            "1" if action.get("replace_all") else "0", encoding="utf-8"
        )
        Path(str(prefix) + ".content").write_text(action.get("content", ""), encoding="utf-8")
        Path(str(prefix) + ".reason").write_text(action.get("reason", "skip"), encoding="utf-8")


def run_backend(backend, image, folder, record, cli, limit):
    wait_for_memory()
    exe = "docker" if backend == "docker" else cli
    name = "agent-" + secrets.token_hex(10)
    env = dict(os.environ, PVISOR_GUEST_KERNEL="linux")
    args = [
        exe,
        "run",
        "--rm",
        "--name",
        name,
        "--network",
        "none",
        "--cpus",
        "2",
        "--memory",
        "4g",
        "-v",
        f"{folder}:/inputs:ro",
        "--entrypoint",
        "/bin/bash",
        image,
        "/inputs/guest.sh",
    ]
    print(backend, flush=True)
    start = time.monotonic()
    code = None
    with (record / f"{backend}.log").open("wb") as log:
        try:
            code = subprocess.run(
                args, env=env, stdout=log, stderr=subprocess.STDOUT, timeout=limit
            ).returncode
        except subprocess.TimeoutExpired:
            code = 124
        finally:
            if code != 0:
                subprocess.run(
                    [exe, "rm", "-f", name],
                    env=env,
                    stdout=log,
                    stderr=subprocess.STDOUT,
                    timeout=60,
                )
    leftover = subprocess.run(
        ["docker", "ps", "-aq", "--filter", f"name=^{name}$"],
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
    )
    if leftover.stdout.strip():
        subprocess.run(
            ["docker", "rm", "-f", name], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL
        )
    return dict(exit=code, seconds=round(time.monotonic() - start, 3))


def run(task, selection, config, replay):
    backends = BACKENDS if selection == "all" else (selection,)
    work = task / ".work"
    work.mkdir(exist_ok=True)
    record = Path(tempfile.mkdtemp(prefix=selection + "-", dir=work))
    print(record, flush=True)
    cli = Path(os.environ.get("PVISOR_BIN", HERE.parents[1] / "target/debug/pvisor")).resolve()
    guest = (HERE / "guest.sh").read_bytes()
    summary = dict(
        selection=selection, config=config, guest_sha256=hashlib.sha256(guest).hexdigest(), runs={}
    )
    path = record / "summary.json"
    path.write_text(json.dumps(summary))
    if selection != "docker":
        summary["binary_sha256"] = hashlib.sha256(cli.read_bytes()).hexdigest()
    with tempfile.TemporaryDirectory(dir=record) as tmp:
        folder = Path(tmp)
        raw = (task / "replay.json").read_bytes()
        if hashlib.sha256(raw).hexdigest() != config["replay_sha256"]:
            raise ValueError("input changed")
        write_plan_inputs(folder, replay, guest)
        for backend in backends:
            limit = 1200 + (len(replay["actions"]) + 2) * replay.get("timeout", 90)
            result = run_backend(backend, config["image"], folder, record, cli, limit)
            summary["runs"][backend] = result
            path.write_text(json.dumps(summary, indent=2) + "\n")
    if selection != "all":
        if summary["runs"][selection]["exit"]:
            raise ValueError(f"{selection} failed: {record}")
        evidence(record / f"{selection}.log", replay)
    return record


def latest(task):
    return max((task / ".work").glob("all-*"), key=lambda p: p.stat().st_mtime_ns, default=None)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("number", type=int, choices=ROWS)
    parser.add_argument(
        "mode", nargs="?", default="all", choices=("all", "prepare", "verify", *BACKENDS)
    )
    parser.add_argument("--record", type=Path)
    parser.add_argument("--strict", action="store_true")
    args = parser.parse_args()
    if args.record and args.mode != "verify":
        parser.error("--record requires verify")
    task = HERE / "tasks" / str(args.number)
    config, replay = inputs(task)
    if args.mode == "prepare":
        print(args.number, config["id"], len(replay["actions"]), "actions verified")
        return 0
    if args.mode == "verify":
        record = args.record or latest(task)
        if not record:
            parser.error("no two-backend record")
    else:
        record = run(task, args.mode, config, replay)
        if args.mode != "all":
            return 0
    report = verify(record, config, replay, args.strict)
    print(json.dumps(report, indent=2))
    return int(not report["consistent"])


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, KeyError, TypeError, subprocess.SubprocessError) as exc:
        sys.exit(f"agent-replay: {exc}")
