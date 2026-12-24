"""Run a pinned SWE-bench trace or verify saved evidence offline."""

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
BACKENDS = ("docker", "linux-fw", "rngk")
with (HERE / "cohort.csv").open(encoding="utf-8") as stream:
    ROWS = dict(enumerate(csv.DictReader(stream), 1))


def inputs(task):
    number = int(task.name)
    row = ROWS[number]
    config = json.loads((task / "task.json").read_bytes())
    raw = (task / "replay.json").read_bytes()
    replay = json.loads(raw)
    image = "docker.io/swebench/sweb.eval.x86_64." + row["instance"].replace("__", "_1776_")
    if (
        config["number"] != number
        or config["instance"] != row["instance"]
        or not re.fullmatch(re.escape(image) + r"@sha256:[0-9a-f]{64}", config["image"])
        or hashlib.sha256(raw).hexdigest() != config["replay_sha256"]
        or replay["environment"]["image"] != image + ":latest"
        or len(replay["actions"]) != int(row["actions"])
    ):
        raise ValueError(f"input mismatch: {task}")
    return config, replay


def evidence(log, replay):
    expected = [a["id"] for a in replay["actions"]] + [replay["submit"]["id"], "git-diff"]
    events = [
        json.loads(line[4:]) for line in log.read_bytes().splitlines() if line.startswith(b"SWE:")
    ]
    if [event["id"] for event in events] != expected:
        raise ValueError(f"missing or out-of-order events: {log}")
    for event in events:
        if type(event["exit"]) is not int or not re.fullmatch("[0-9a-f]{64}", event["sha256"]):
            raise ValueError(f"invalid result: {log}")
    if events[-1]["exit"] or events[-2]["exit"]:
        raise ValueError(f"submission or git diff failed: {log}")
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
        submission_equal=reference[-2]["sha256"] == events[-2]["sha256"],
        diff_equal=reference[-1]["sha256"] == events[-1]["sha256"],
    )


def verify(record, config, replay, strict=False):
    summary = json.loads((record / "summary.json").read_bytes())
    if (
        summary["config"] != config
        or summary["selection"] != "all"
        or set(summary["runs"]) != set(BACKENDS)
    ):
        raise ValueError("not a three-backend record for this task")
    results = {}
    for backend in BACKENDS:
        if summary["runs"][backend]["exit"] != 0:
            raise ValueError(f"{backend} failed: {record}")
        results[backend] = evidence(record / f"{backend}.log", replay)
    checks = {b: compare(results["docker"], results[b]) for b in BACKENDS[1:]}
    consistent = all(
        c["first_exit_difference"] is None
        and c["submission_equal"]
        and c["diff_equal"]
        and (not strict or c["first_output_difference"] is None)
        for c in checks.values()
    )
    history = [a["exit"] for a in replay["actions"]]
    changed = [i for i, code in enumerate(history, 1) if results["docker"][i - 1]["exit"] != code]
    return dict(
        consistent=consistent,
        checks=checks,
        official="not evaluated",
        docker_vs_history=changed,
        record=str(record),
    )


def run_backend(backend, image, folder, record, cli, limit):
    exe = "docker" if backend == "docker" else cli
    name = "swe-" + secrets.token_hex(10)
    env = dict(os.environ, PVISOR_GUEST_KERNEL="rust-native" if backend == "rngk" else "linux")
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
        "/opt/miniconda3/bin/python",
        image,
        "-I",
        "-B",
        "/inputs/guest.py",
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
    return dict(exit=code, seconds=round(time.monotonic() - start, 3))


def run(task, selection, config, replay):
    backends = BACKENDS if selection == "all" else (selection,)
    work = task / ".work"
    work.mkdir(exist_ok=True)
    record = Path(tempfile.mkdtemp(prefix=selection + "-", dir=work))
    print(record, flush=True)
    cli = Path(os.environ.get("PVISOR_BIN", HERE.parents[1] / "target/debug/pvisor")).resolve()
    guest = (HERE / "guest.py").read_bytes()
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
        (folder / "replay.json").write_bytes(raw)
        (folder / "guest.py").write_bytes(guest)
        for backend in backends:
            limit = 1200 + (len(replay["actions"]) + 2) * replay["environment"]["timeout"]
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
        print(args.number, config["instance"], len(replay["actions"]), "actions verified")
        return 0
    if args.mode == "verify":
        record = args.record or latest(task)
        if not record:
            parser.error("no three-backend record")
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
        sys.exit(f"SWE-bench: {exc}")
