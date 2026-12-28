"""Read the public replay evidence. Command data stays outside the checkout."""

import argparse
import json
from pathlib import Path

from . import audit


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--json", action="store_true", help="print the offline report as JSON")
    parser.add_argument("--pack", type=Path, help="private nine-trace directory or locked v1 pack")
    parser.add_argument(
        "--prepare", type=Path, help="write guest archives to a new private directory"
    )
    args = parser.parse_args()
    if args.prepare and not args.pack:
        parser.error("--prepare requires --pack")
    run, cohort, traces = audit.load()
    result = audit.report(run, cohort, traces)
    if args.pack:
        from .prepare import validate, write_guests

        plans = validate(args.pack, run, traces)
        result["verified_commands"] = sum(len(plan["steps"]) for plan in plans.values())
        if args.prepare:
            write_guests(args.prepare, plans)
    if args.json:
        print(json.dumps(result, indent=2))
    else:
        audit.display(result)
        if args.pack:
            print("Verified private commands", result["verified_commands"])
        if args.prepare:
            print("Wrote private guest archives to", args.prepare)


if __name__ == "__main__":
    main()
