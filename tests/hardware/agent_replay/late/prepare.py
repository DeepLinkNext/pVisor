"""Verify private commands against public locks without running or logging them."""

import json
from zipfile import ZipFile

from .. import dataset
from .audit import HERE


def validate(pack, run, traces):
    subset = pack / "nine.json"
    if subset.exists():
        index = json.loads(subset.read_bytes())
        if (
            index["group"] != "Table1-48x4"
            or index["manifest_sha256"] != dataset.LOCK["manifest_sha256"]
            or set(index["traces"]) != set(run["traces"])
        ):
            raise ValueError("unexpected nine-trace catalog")
    else:
        catalog = dataset.manifest(pack)

    plans = {}
    for slot, rows in traces.items():
        lock = run["traces"][str(slot)]
        if subset.exists():
            meta = index["traces"][str(slot)]
            path = pack / "traces" / f"T{slot:03}.jsonl"
            raw = dataset.checked(path, meta["file_sha256"])
            steps = [json.loads(line) for line in raw.splitlines()]
            if meta["terminal_wait_s"] != lock["terminal_wait_s"] or any(
                step["wait_before_s"] != float(row["wait_s"]) for step, row in zip(steps, rows)
            ):
                raise ValueError(f"wait mismatch for slot {slot}")
        else:
            meta, steps = dataset.load(pack, catalog, "Table1-48x4", slot)
        dataset.validate(steps, lock["steps"], lock["commands_sha256"])
        if meta["base"] != lock["base"] or meta["candidate"] != lock["candidate"]:
            raise ValueError(f"wrong base or candidate for slot {slot}")
        plan = []
        for row, step in zip(rows, steps):
            if (
                step["sha256"] != row["sha256"]
                or int(step["timeout"]) != int(row["ref_timeout"])
                or (-1 if step["timeout"] else step["rc"]) != int(row["ref_rc"])
            ):
                raise ValueError(f"reference mismatch for slot {slot} step {row['step']}")
            plan.append(
                dict(
                    command=step["command"],
                    wait_s=float(row["wait_s"]),
                    ref_rc=int(row["ref_rc"]),
                    ref_timeout=bool(int(row["ref_timeout"])),
                )
            )
        plans[slot] = dict(
            slot=slot,
            base=lock["base"],
            commands_sha256=lock["commands_sha256"],
            terminal_wait_s=lock["terminal_wait_s"],
            steps=plan,
        )
    return plans


def write_guests(out, plans):
    if out.resolve().is_relative_to(dataset.HERE.parents[2]):
        raise ValueError("keep private archives outside the checkout")
    out.mkdir(mode=0o700)
    for slot, plan in plans.items():
        path = out / f"T{slot:03}.pyz"
        with ZipFile(path, "x") as archive:
            archive.write(HERE / "guest.py", "__main__.py")
            archive.writestr("plan.json", dataset.encode(plan))
        path.chmod(0o600)
