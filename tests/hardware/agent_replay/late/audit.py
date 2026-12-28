"""Rebuild the paired comparisons from relative timestamps and cgroup counters."""

import csv
import io
import json
from collections import defaultdict
from pathlib import Path

from ..dataset import checked

HERE = Path(__file__).resolve().parent
ARMS = ("r101", "ae")
WINDOW = 1200
GIB = 2**30


def load():
    run = json.loads((HERE / "run.json").read_bytes())

    def read(name):
        data = checked(HERE / name, run["sha256"][name])
        return list(csv.DictReader(io.StringIO(data.decode())))

    cohort = read("cohort.csv")
    if [int(r["slot"]) for r in cohort] != list(range(1, 193)):
        raise ValueError("missing or unordered cohort slots")
    traces = defaultdict(list)
    for row in read("steps.csv"):
        traces[int(row["slot"])].append(row)
    if set(traces) != set(map(int, run["traces"])):
        raise ValueError("unexpected trace membership")
    for slot, rows in traces.items():
        n = run["traces"][str(slot)]["steps"]
        if [int(r["step"]) for r in rows] != list(range(1, n + 1)):
            raise ValueError(f"incomplete plan for slot {slot}")
    return run, cohort, traces


def pairs(rows):
    """Keep the common prefix of receipts before cutoff, retaining failures."""
    last = {arm: 0.0 for arm in ARMS}
    diverged = False
    for row in rows:
        timing = {}
        matched = row["ref_timeout"] == "0"
        for arm in ARMS:
            end = row[arm + "_end_s"]
            if not end or float(end) >= WINDOW:
                return
            start = float(row[arm + "_begin_s"])
            end = float(end)
            guest = float(row[arm + "_guest_s"])
            if not (last[arm] <= start <= end and 0 <= guest <= end - start + 1e-6):
                raise ValueError(f"invalid {arm} timing in {row['slot']}/{row['step']}")
            timeout = int(row[arm + "_timeout"])
            matched &= not timeout and row[arm + "_rc"] == row["ref_rc"]
            timing[arm] = dict(
                guest=guest, other=end - start - guest, gap=start - last[arm], timeout=timeout
            )
            last[arm] = end
        diverged |= not matched
        yield dict(**timing, matched=matched, prefix=not diverged)


def totals(items):
    return dict(
        steps=len(items),
        **{
            arm: {
                k: round(sum(x[arm][k] for x in items), 6)
                for k in ("guest", "other", "gap", "timeout")
            }
            for arm in ARMS
        },
    )


def report(run, cohort, traces):
    # Membership comes from VMM exits, independently of step status or completion.
    live = {
        arm: {int(r["slot"]) for r in cohort if float(r[arm + "_exit_s"]) > run["leaf_s"]}
        for arm in ARMS
    }
    if not live["ae"] <= live["r101"] or live["r101"] - live["ae"] != set(traces):
        raise ValueError("VMM exit records disagree with the selected slots")

    def charge(r):
        # memory.stat file already includes shmem.
        return sum(int(r[f"r101_{k}_bytes"]) for k in ("anon", "file", "kernel"))

    paired = []
    slots = {}
    for slot, rows in traces.items():
        vm = cohort[slot - 1]
        items = list(pairs(rows))
        prefix = [item for item in items if item["prefix"]]
        if len(prefix) != int(vm["prefix_steps"]) or any(
            abs(sum(x[arm]["guest"] for x in prefix) - float(vm[arm + "_prefix_s"])) > 1e-5
            for arm in ARMS
        ):
            raise ValueError(f"prefix disagreement for slot {slot}")
        waits = (
            sum(float(row["wait_s"]) for row in rows) + run["traces"][str(slot)]["terminal_wait_s"]
        )
        slots[slot] = dict(
            r101_guest_plus_planned_wait_s=round(waits + sum(x["r101"]["guest"] for x in items), 6),
            **totals(items),
            planned=len(rows),
            prefix=len(prefix),
            charge_gib=round(charge(vm) / GIB, 4),
        )
        paired.extend(items)
    late = [
        [slot, int(r["step"])]
        for slot, rows in traces.items()
        for r in rows
        if r["r101_end_s"] and float(r["r101_end_s"]) >= WINDOW
    ]
    return dict(
        live={arm: len(ids) for arm, ids in live.items()},
        gap_gib=round(
            (run["r101"]["memory_current_bytes"] - run["ae"]["memory_current_bytes"]) / GIB, 6
        ),
        extra_charge_gib=round(sum(charge(cohort[i - 1]) for i in traces) / GIB, 6),
        planned=sum(map(len, traces.values())),
        late_r101_receipts=late,
        common=totals(paired),
        matched=totals([x for x in paired if x["matched"]]),
        prefix=totals([x for x in paired if x["prefix"]]),
        cohort_prefix=dict(
            steps=sum(int(r["prefix_steps"]) for r in cohort),
            **{arm: round(sum(float(r[arm + "_prefix_s"]) for r in cohort), 6) for arm in ARMS},
        ),
        slots=slots,
    )


def display(result):
    print(
        "Live VMs",
        result["live"],
        "group gap (GiB)",
        result["gap_gib"],
        "extra leaf charges (GiB)",
        result["extra_charge_gib"],
    )
    print("Planned steps", result["planned"], "late r101 receipts", result["late_r101_receipts"])
    print("Summed VM seconds, each pair in r101 / AgentENV order")
    print("group          steps        guest            other          between      timeouts")
    for name in ("common", "matched", "prefix"):
        group = result[name]
        print(
            f"{name:13} {group['steps']:5}",
            *(f"{group['r101'][k]:8.2f}/{group['ae'][k]:7.2f}" for k in ("guest", "other", "gap")),
            f"{group['r101']['timeout']:4}/{group['ae']['timeout']}",
        )
    print("All 192 up to first deviation, guest seconds", result["cohort_prefix"])
    print(
        "Guest time plus planned waits over 1200 s on r101",
        [
            i
            for i, slot in result["slots"].items()
            if slot["r101_guest_plus_planned_wait_s"] > WINDOW
        ],
    )
    print("slot    paired/plan       guest seconds      leaf GiB")
    for slot, row in result["slots"].items():
        print(
            f"{slot:4}      {row['steps']:3}/{row['planned']:<3}     "
            f"{row['r101']['guest']:8.2f}/{row['ae']['guest']:7.2f}      {row['charge_gib']:6.2f}"
        )
