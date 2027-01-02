"""Run the Linux compatibility inventory in disposable RNGK + LSM guests."""

import argparse
import json
import os
import re
import subprocess
import tempfile
from collections import defaultdict
from pathlib import Path

from stage_stress import guard


def inventory(kit):
    rows = subprocess.check_output([kit, "list"], text=True, timeout=15)
    cases = {}
    for line in rows.splitlines():
        name, _, limits = line.split("\t")
        match = re.fullmatch(r"(\d+)\.\.=(\d+) CPUs", limits)
        if not match or name in cases or len(name.split("/")) != 3:
            raise ValueError(line)
        low, high = map(int, match.groups())
        cases[name] = range(low, high + 1)
    if not cases:
        raise ValueError("empty compatibility inventory")
    return cases


def check(args, cpus, group, expected):
    guard(args.directory)
    with tempfile.TemporaryDirectory(dir=args.directory) as tmp:
        run = subprocess.run(
            ["timeout", "-k", "3", "60", args.runner, args.kit, "--compat", str(cpus), group],
            env={**os.environ, "TMPDIR": tmp, "PVISOR_GUEST_KERNEL": "rust-native"},
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
        )
    lines = run.stdout.splitlines()
    passed = False
    problem = ""
    try:
        if run.returncode != 0 or not lines or lines[-1] != "LINUX_COMPAT_OK":
            raise ValueError(f"exit={run.returncode}, missing verified completion")
        header = json.loads(lines[0])
        if header["target"] != "rngk" or header["arch"] != "x86_64" or not header["release"]:
            raise ValueError("unexpected guest kernel")
        receipt = re.search(r"^compat recovered=(\d+) base=(\d+)$", run.stderr, re.M)
        if not receipt or int(receipt[1]) <= int(receipt[2]):
            raise ValueError("missing recovered LSM revision")
        observed = [json.loads(line) for line in lines[1:-1]]
        if [row["id"] for row in observed] != sorted(expected):
            raise ValueError("missing, duplicate or unexpected guest rows")
        if not all("Ok" in row["result"] for row in observed):
            raise ValueError("guest observation error")
        passed = True
    except (ValueError, KeyError, TypeError) as error:
        problem = f"{error}: {run.stdout[-350:]} {run.stderr[-450:]}"
    print(
        json.dumps(
            {
                "cpus": cpus,
                "filter": group,
                "cases": len(expected),
                "passed": passed,
                "error": problem,
            }
        ),
        flush=True,
    )
    return passed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runner", type=Path)
    parser.add_argument("kit", type=Path)
    parser.add_argument("--directory", type=Path, default=Path(tempfile.gettempdir()))
    args = parser.parse_args()
    args.runner = args.runner.resolve(strict=True)
    args.kit = args.kit.resolve(strict=True)
    args.directory = args.directory.resolve(strict=True)
    cases = inventory(args.kit)
    passed, failed = set(), set()
    for cpus in (1, 4):
        groups = defaultdict(list)
        for name, allowed in cases.items():
            if cpus not in allowed:
                continue
            category = name.split("/")[0]
            # One unsupported WAL operation poisons the entire device until reboot.
            group = name if category in ("vfs", "virtiofs") else category
            groups[group].append(name)
        for group, names in groups.items():
            if check(args, cpus, group, names):
                passed.update(names)
            else:
                failed.update(names)
    missing = cases.keys() - (passed | failed)
    print(
        json.dumps(
            {
                "inventory": len(cases),
                "passed_all_profiles": len(passed - failed),
                "failed_groups_cover": sorted(failed),
                "missing": sorted(missing),
            }
        )
    )
    return int(bool(failed or missing))


if __name__ == "__main__":
    raise SystemExit(main())
