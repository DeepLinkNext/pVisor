"""Create or check the numbered Terminal-Bench entry points."""

import argparse
import json
import os
from pathlib import Path

ROOT = Path(__file__).resolve().parent


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    tasks = {}
    for config in sorted(ROOT.glob("*/task.json")):
        if config.is_symlink() or config.parent.is_symlink():
            raise SystemExit(f"Expected a local task.json: {config}")
        number = json.loads(config.read_text())["number"]
        if type(number) is not int or number < 1 or config.parent.name != str(number):
            raise SystemExit(f"Invalid or mismatched task number: {config}")
        tasks[number] = config

    entries = {"test.sh": "entry.sh", "verify.sh": "verify.py"}
    for name in ("run", "prepare", "docker", "linux-fw", "rngk"):
        entries[f"{name}.sh"] = "run.sh"
    if not tasks or not all(os.access(ROOT / name, os.X_OK) for name in entries.values()):
        raise SystemExit("Missing tasks or shared executables")
    expected = {str(n) for n in tasks}
    stale = [p.name for p in ROOT.iterdir() if p.name.isdecimal() and p.name not in expected]
    if stale:
        raise SystemExit(f"Unexpected numbered entries: {stale}")
    for config in tasks.values():
        directory = config.parent
        obsolete = directory / "reproduce.sh"
        if obsolete.is_symlink() and os.readlink(obsolete) == "../entry.sh":
            if args.check:
                raise SystemExit(f"Run index.py to remove obsolete link: {obsolete}")
            obsolete.unlink()
        for name, script in entries.items():
            target = ROOT / script
            link = directory / name
            if not args.check and not link.is_symlink() and not link.exists():
                link.symlink_to(os.path.relpath(target, directory))
            if not link.is_symlink() or link.resolve() != target:
                raise SystemExit(f"Expected {link} -> {target}")
    print(f"Verified {len(tasks)} numbered tasks")


if __name__ == "__main__":
    main()
