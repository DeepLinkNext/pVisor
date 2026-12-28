"""Run a prepared private trace inside a disposable, offline Linux guest."""

import argparse
import hashlib
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path
from zipfile import ZipFile


def run_step(command, directory):
    start = time.monotonic()
    with tempfile.TemporaryFile(dir=directory) as out, tempfile.TemporaryFile(dir=directory) as err:
        proc = subprocess.Popen(
            ["/bin/sh", "-c", command],
            start_new_session=True,
            stdin=subprocess.DEVNULL,
            stdout=out,
            stderr=err,
        )
        try:
            rc = proc.wait(timeout=60)
        except subprocess.TimeoutExpired:
            stop_group(proc)
            return dict(rc=-1, timeout=True, guest_s=time.monotonic() - start)
        return dict(rc=rc, timeout=False, guest_s=time.monotonic() - start)


def stop_group(proc):
    deadline = time.monotonic() + 60
    try:
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    proc.wait(timeout=60)
    while time.monotonic() < deadline:
        for path in Path("/proc").glob("[0-9]*/stat"):
            try:
                fields = path.read_bytes().rsplit(b") ", 1)[1].split()
            except (FileNotFoundError, ProcessLookupError):
                continue
            if int(fields[2]) == proc.pid and fields[0] not in (b"Z", b"X"):
                break
        else:
            return
        time.sleep(0.25)
    raise RuntimeError("timed-out process group is still active")


def check_checkout(base, arm):
    if sys.platform != "linux" or os.geteuid() != 0:
        raise RuntimeError("requires root inside a disposable Linux guest")
    wal = "PVISOR_ROOT_WAL=1" in Path("/proc/cmdline").read_text().split()
    if wal != (arm == "rngk"):
        raise RuntimeError("unexpected root WAL mode")
    os.chdir("/app")
    os.environ["PWD"] = "/app"

    def git(*args):
        return subprocess.check_output(["git", *args], timeout=30).decode().strip()

    head = git("rev-parse", "HEAD")
    if git("rev-parse", "--disambiguate=" + base) != head or git("status", "--porcelain"):
        raise RuntimeError("unexpected or dirty initial checkout")
    for key, value in (("user.name", "SWE Replay"), ("user.email", "swe-replay@example.invalid")):
        try:
            if git("config", "--get", key):
                continue
        except subprocess.CalledProcessError as exc:
            if exc.returncode != 1:
                raise
        git("config", "--local", key, value)
    return head


def replay(plan, arm):
    directory = "/dev/shm" if arm == "rngk" else None
    start = time.monotonic()
    deadline = start + 1200

    def pause(seconds):
        time.sleep(min(seconds, max(0, deadline - time.monotonic())))
        return time.monotonic() < deadline

    for i, row in enumerate(plan["steps"], 1):
        if not pause(row["wait_s"]):
            return False
        begin = time.monotonic()
        result = run_step(row["command"], directory)
        end = time.monotonic()
        receipt = dict(
            slot=plan["slot"],
            arm=arm,
            step=i,
            begin_s=begin - start,
            end_s=end - start,
            within_window=end < deadline,
            **result,
        )
        receipt["status_matches"] = (
            result["timeout"] == row["ref_timeout"] and result["rc"] == row["ref_rc"]
        )
        print(json.dumps(receipt), flush=True)
        if end >= deadline:
            return False
    return pause(plan["terminal_wait_s"])


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--execute-in-guest", choices=("rngk", "agentenv"))
    args = parser.parse_args()
    with ZipFile(sys.argv[0]) as archive:
        plan = json.loads(archive.read("plan.json"))
    raw = json.dumps(
        [r["command"] for r in plan["steps"]], ensure_ascii=False, separators=(",", ":")
    ).encode()
    if hashlib.sha256(raw).hexdigest() != plan["commands_sha256"]:
        raise ValueError("changed commands")
    if not args.execute_in_guest:
        print("Checked slot", plan["slot"], "steps", len(plan["steps"]))
        return
    arm = args.execute_in_guest
    head = check_checkout(plan["base"], arm)
    print(
        json.dumps(
            dict(slot=plan["slot"], arm=arm, base=head, commands_sha256=plan["commands_sha256"])
        ),
        flush=True,
    )
    finished = replay(plan, arm)
    print(json.dumps(dict(slot=plan["slot"], arm=arm, finished=finished)), flush=True)


if __name__ == "__main__":
    main()
