"""Bounded Linux/KVM acceptance: writer, fresh reader and original reader per round."""

import argparse
import json
import math
import os
import re
import resource
import shutil
import subprocess
import tempfile
from pathlib import Path


def guard(directory):
    available = int(Path("/proc/meminfo").read_text().split("MemAvailable:")[1].split()[0])
    if available < 8 * 1024**2 or shutil.disk_usage(directory).free < 6 * 1024**3:
        raise RuntimeError("insufficient memory or storage reserve")
    if os.getloadavg()[0] > min(6, (os.cpu_count() or 1) / 2):
        raise RuntimeError("host load above test budget")
    for name, limit in [("memory", 1), ("io", 5)]:
        pressure = Path("/proc/pressure", name).read_text()
        if float(pressure.split("full avg10=")[1].split()[0]) > limit:
            raise RuntimeError(f"high {name} pressure")


def run(args, size):
    guard(args.directory)
    with tempfile.TemporaryDirectory(dir=args.directory) as tmp:
        result = subprocess.run(
            [
                "timeout",
                "-k",
                "2",
                "20",
                str(args.runner.resolve()),
                str(args.payload.resolve()),
                "--stress",
                str(size),
            ],
            env={**os.environ, "TMPDIR": str(Path(tmp).resolve())},
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            text=True,
            check=True,
        )
    values = dict(re.findall(r"^(\w+) elapsed_us=(\d+) rngk-stage-ok", result.stdout, re.M))
    guest = dict(re.findall(r"^(\w+) .*guest_us=(\d+)$", result.stdout, re.M))
    receipt = re.search(r"^recovered=(\d+) base=(\d+) ", result.stdout, re.M)
    if (
        set(values) != {"write", "verify", "original"}
        or set(guest) != {"write", "verify"}
        or not receipt
        or int(receipt[1]) - int(receipt[2]) < args.min_revisions
    ):
        raise RuntimeError(result.stdout)
    return {key: int(value) for key, value in values.items()} | {
        "guest_" + key: int(value) for key, value in guest.items()
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runner", type=Path)
    parser.add_argument("payload", type=Path)
    parser.add_argument("--directory", type=Path, default=Path("target"))
    parser.add_argument("--rounds", type=int, default=3, choices=range(1, 11))
    parser.add_argument("--sizes", nargs="+", type=int, default=[128, 512, 2048])
    parser.add_argument("--min-revisions", type=int, default=1)
    args = parser.parse_args()
    if args.min_revisions < 1:
        parser.error("expected at least one new revision")
    if len(args.sizes) > 3 or not all(2 <= n <= 2048 for n in args.sizes):
        parser.error("use at most three sizes in the range 2..2048")
    for size in args.sizes:
        rows = [run(args, size) for _ in range(args.rounds)]
        summary = {}
        for step in rows[0]:
            times = sorted(row[step] for row in rows)
            summary[step] = {
                f"p{p}_us": times[math.ceil(len(times) * p / 100) - 1] for p in (50, 95)
            }
        print(
            json.dumps(
                {
                    "files": size,
                    "rounds": args.rounds,
                    "timings": summary,
                    "peak_child_kib": resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss,
                    "samples": rows,
                }
            ),
            flush=True,
        )


if __name__ == "__main__":
    main()
