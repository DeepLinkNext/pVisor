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
    for config in sorted((ROOT.parent / "terminal_bench").glob("*/task.json")):
        number = json.loads(config.read_text())["number"]
        if type(number) is not int or number < 1 or number in tasks:
            raise SystemExit(f"Invalid or duplicate task number: {config}")
        tasks[number] = config

    if not tasks or not all(os.access(ROOT / name, os.X_OK) for name in ("entry.sh", "verify.py")):
        raise SystemExit("Missing tasks or executable entry.sh/verify.py")
    expected = {str(n) for n in tasks}
    stale = [p.name for p in ROOT.iterdir() if p.name.isdecimal() and p.name not in expected]
    if stale:
        raise SystemExit(f"Unexpected numbered entries: {stale}")
    for number, config in sorted(tasks.items()):
        directory = ROOT / str(number)
        if directory.is_symlink():
            raise SystemExit(f"Expected a real directory: {directory}")
        if not args.check:
            directory.mkdir(exist_ok=True)
        obsolete = directory / "reproduce.sh"
        if obsolete.is_symlink() and os.readlink(obsolete) == "../entry.sh":
            if args.check:
                raise SystemExit(f"Run index.py to remove obsolete link: {obsolete}")
            obsolete.unlink()
        for name, target in (
            ("task.json", config),
            ("test.sh", ROOT / "entry.sh"),
            ("verify.sh", ROOT / "verify.py"),
        ):
            link = directory / name
            if not args.check and not link.is_symlink() and not link.exists():
                link.symlink_to(os.path.relpath(target, directory))
            if not link.is_symlink() or link.resolve() != target:
                raise SystemExit(f"Expected {link} -> {target}")
    print(f"Verified {len(tasks)} numbered tasks")


if __name__ == "__main__":
    main()
