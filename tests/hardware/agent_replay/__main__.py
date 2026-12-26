"""Explicit execution only. The default invocation validates the public fixture."""

import argparse
from pathlib import Path

from . import dataset, report, runner


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pack", type=Path)
    parser.add_argument("--group", choices=dataset.LOCK["groups"], default="Original-113")
    parser.add_argument("--slot", type=int, help="one-based position in the locked cohort")
    parser.add_argument("--inputs", type=Path, help="private task and OCI input directory")
    parser.add_argument("--image", help="registry image shared by all three backends")
    parser.add_argument("--docker-image", help="already imported local tag matching --image digest")
    parser.add_argument("--pvisor", default="pvisor")
    parser.add_argument("--out", type=Path)
    parser.add_argument(
        "--execute", action="store_true", help="run trusted commands as root in guests"
    )
    parser.add_argument("--report", type=Path, help="compare a saved run without starting guests")
    args = parser.parse_args()
    if args.report and (args.execute or args.out):
        parser.error("--report cannot be used with --execute or --out")
    if args.pack and args.slot is None:
        if args.execute or args.report:
            parser.error("select a single --slot before executing")
        dataset.verify(args.pack)
        return
    if args.pack:
        meta, steps = dataset.load(args.pack, dataset.manifest(args.pack), args.group, args.slot)
    else:
        if args.slot is not None or args.inputs or args.group != "Original-113":
            parser.error("external selection requires --pack")
        meta, steps = dataset.smoke()
    print(meta["id"], len(steps), "commands", meta["commands_sha256"])
    if args.report:
        return int(not report.compare(args.report, meta, steps)["aligned"])
    if not args.execute:
        return
    if not args.out or args.out.exists():
        parser.error("--execute requires a new --out directory")
    if args.pack:
        if not args.inputs or not args.image:
            parser.error("full traces require --inputs and --image pinned by digest")
        env = dataset.environment(meta, args.inputs)
    else:
        args.image = args.image or "python:3.12-bookworm"
        env = {"PATH": "/usr/local/bin:/usr/bin:/bin", "LC_ALL": "C"}
    runner.run(args, meta, steps, env)
    return int(not report.compare(args.out, meta, steps)["aligned"])


if __name__ == "__main__":
    raise SystemExit(main())
