"""Bounded Linux KVM stress using the same runtime and probes as the PR tests."""

import argparse
import json
import os
import random
import shutil
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

PROBES = {
    "rcu_idle": (2, "RCU_IDLE_OK"),
    "compat-procfs": (1, "LINUX_COMPAT_OK"),
    "compat-syscall": (1, "LINUX_COMPAT_OK"),
}
ROOT_STAGE = Path(__file__).with_name("root_stage.py").resolve()
PRESSURE = ROOT_STAGE.parents[2] / "benchmark/filesystem/wal_scan_reclaim.py"
STAGES = {
    "chaos": ("pvisor", "verified publications and restart passed"),
    "pipeline": ("vm_api_case", "stopped during barrier: prefix intact"),
    "executor": ("vm_root_stage", "executor: checkpoint, restart and stage isolation passed"),
    "docker": ("pvisor", "docker: checkpoint, restart and stage isolation passed"),
}


def cycle(rng):
    cases = [
        (name, cpus, rng.choice((128, 256)))
        for name, (minimum, _) in PROBES.items()
        for cpus in (1, 2, 4, 8)
        if cpus >= minimum
    ]
    rng.shuffle(cases)
    stages = [*STAGES, "pressure"]
    for index, stage in enumerate(stages):
        if stage == "chaos":
            yield stage, rng.getrandbits(64), rng.choice((4, 8, 10, 12, 16))
        else:
            yield stage, None, None
        yield from cases[index :: len(stages)]


def run_case(binary, case, log):
    name, first, second = case
    with tempfile.TemporaryDirectory(prefix="rngk-") as tmp:
        env = dict(os.environ, TMPDIR=tmp, PVISOR_GUEST_KERNEL="rust-native")
        if name == "pressure":
            # The fixture and results both create a directory named pressure.
            output = Path(tmp) / "output"
            output.mkdir()
            env.update(
                RUNNER_TEMP=tmp,
                SCAN_OUTPUT=str(output),
                SCAN_TREE=str(Path(tmp) / "repo"),
                SCAN_ROOT=str(binary),
                SCAN_DOCKER=str(binary / "pvisor"),
                PVISOR_CACHE_SERVER="off",
            )
            cmd = [sys.executable, PRESSURE, "--verify-pressure-only"]
            marker = "All 4,096 pressure files have a Zstd frame descriptor."
            timeout = 300
        elif name in STAGES:
            exe, marker = STAGES[name]
            cmd = [sys.executable, ROOT_STAGE, name, binary / exe, binary / "root-stage"]
            if name == "chaos":
                cmd.extend(["--seed", str(first), "--waves", str(second), "--rounds", "4"])
            timeout = 600
        else:
            root = Path(tmp) / "root"
            (root / "etc").mkdir(parents=True)
            (root / "etc/hosts").write_text("127.0.0.1 localhost\n::1 localhost\n")
            compat = name.startswith("compat-")
            shutil.copy2(binary / ("pvisor-linux-compat" if compat else name), root / "probe")
            marker = PROBES[name][1]
            cmd = [
                binary / "vm_api_case",
                "--rootfs",
                root,
                "--cpus",
                str(first),
                "--memory",
                str(second),
                "--task-stdio",
                "--",
                "/probe",
            ]
            if compat:
                env["PVISOR_RNGK_SYSCALL_PROFILE"] = "1"
                cmd.extend(["probe", "rngk", "--verify", "--filter", name.removeprefix("compat-")])
            timeout = 45
        with log.open("wb") as stream:
            with subprocess.Popen(
                cmd,
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=stream,
                stderr=subprocess.STDOUT,
                start_new_session=True,
            ) as proc:
                try:
                    status = proc.wait(timeout=timeout)
                except subprocess.TimeoutExpired:
                    os.killpg(proc.pid, signal.SIGKILL)
                    raise
                if status:
                    raise subprocess.CalledProcessError(status, cmd)
        if marker.encode() not in log.read_bytes():
            raise RuntimeError(f"missing {marker}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--minutes", type=int, required=True)
    parser.add_argument("--seed", type=int, required=True)
    args = parser.parse_args()
    if not 1 <= args.minutes <= 300 or not __debug__:
        parser.error("require 1–300 minutes and enabled assertions")
    args.output.mkdir(parents=True)
    rng = random.Random(args.seed)
    start = time.monotonic()
    deadline = start + 60 * args.minutes
    count = 0
    with (args.output / "events.jsonl").open("x", buffering=1) as events:

        def record(event, **fields):
            print(
                json.dumps(dict(event=event, elapsed=time.monotonic() - start, **fields)),
                file=events,
            )

        record("start", seed=args.seed, minutes=args.minutes, revision=os.getenv("GITHUB_SHA"))
        while time.monotonic() < deadline:
            for case in cycle(rng):
                if time.monotonic() >= deadline:
                    break
                count += 1
                record("launch", index=count, case=case)
                try:
                    if shutil.disk_usage(tempfile.gettempdir()).free < 4 * 2**30:
                        raise RuntimeError("less than 4 GiB free for KVM fixtures")
                    run_case(args.bin.resolve(), case, args.output / f"{case[0]}.log")
                except Exception as error:
                    record("failure", index=count, error=str(error))
                    raise
                record("pass", index=count)
        record("completed", cases=count)
    print(f"RNGK chaos: {count} checks passed, seed={args.seed}")


if __name__ == "__main__":
    main()
