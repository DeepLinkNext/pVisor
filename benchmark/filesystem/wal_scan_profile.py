"""B-FS-ENG cold scan attribution; independent VMs for every diagnostic."""

import csv
import itertools
import json
import os
import subprocess
import sys
from collections import Counter
from pathlib import Path
from statistics import median

out = Path(os.environ["SCAN_OUTPUT"])
logs = out / "profile"
logs.mkdir()
launcher = Path(__file__).with_name("wal_scan_launch.py")
with (out / "trials.tsv").open() as stream:
    trials = list(csv.DictReader(stream, delimiter="\t"))
(expected,) = {(int(r["files"]), int(r["bytes"])) for r in trials}


def capture(block, arm, mode, host=False):
    stem = logs / f"{block}-{arm}-{mode}"
    env = dict(os.environ, PVISOR_FS_PROFILE="1" if host else "0")
    with stem.with_suffix(".err").open("w") as err:
        output = subprocess.check_output(
            [sys.executable, launcher, arm, mode], env=env, stderr=err, text=True, timeout=90
        )
    stem.with_suffix(".out").write_text(output)
    lines = output.strip().splitlines()
    if mode == "walk":
        assert lines == [f"WALK {expected[0]}"], output
    elif mode == "idle":
        assert lines == ["IDLE"], output
    elif mode == "single":
        (single,) = lines
        kind, size = single.split()
        assert kind == "SINGLE" and 0 < int(size) <= 4096, output
    else:
        (scan,) = [line.split() for line in lines if line.startswith("SCAN ")]
        assert tuple(map(int, scan[1:3])) == expected, output
    if not host:
        phases = {
            key: (int(count), int(ns))
            for _, key, count, ns in (line.split() for line in lines if line.startswith("PHASE "))
        }
        assert set(phases) == {"directory", "open", "stat", "read", "close"}
        assert phases["directory"][0] > expected[0]
        for key in ("open", "stat", "close"):
            assert phases[key][0] == expected[0], (key, phases)
        assert phases["read"][0] >= expected[0]
        total = int(scan[3])
        phases["other"] = (1, total - sum(ns for _, ns in phases.values()))
        assert phases["other"][1] >= 0
        phases["total"] = (1, total)
        return phases

    started, final = set(), set()
    counters = Counter()
    for line in stem.with_suffix(".err").read_text().splitlines():
        prefix, _, body = line.partition(" ")
        if prefix not in {"pvisor-fs-profile", "pvisor-fs-profile-start"}:
            continue
        r = json.loads(body)
        component = r["component"]
        if component not in {"virtio-fs-protocol", "virtio-fs-overlay"}:
            continue
        owner = component, r["pid"], r["instance"]
        if prefix.endswith("-start"):
            started.add(owner)
        elif r["final_record"]:
            assert owner not in final
            final.add(owner)
            for op, m in r["measurements"].items():
                if component == "virtio-fs-overlay" and not op.startswith("backend_read_into"):
                    continue
                for stat in ("calls", "total_ns", "units"):
                    counters[op, stat] += m[stat]
    assert started == final and {c for c, _, _ in final} == {
        "virtio-fs-protocol",
        "virtio-fs-overlay",
    }
    return counters


guest = []
host = {"rootfs-wal": [], "rootfs-wal-dir-legacy": [], "rootfs-wal-unbatched": []}
orders = list(itertools.permutations(("idle", "walk", "scan")))
phase_orders = list(itertools.permutations(("native", "rootfs-wal", "rootfs-wal-dir-legacy")))
host_orders = list(itertools.permutations(host))
for i in range(12):
    guest.append({arm: capture(i, arm, "phases") for arm in phase_orders[i % len(phase_orders)]})
    for arm in host_orders[i % len(host_orders)]:
        host[arm].append(
            {mode: capture(i, arm, mode, host=True) for mode in orders[i % len(orders)]}
        )

print("### First scan in the default Docker WAL rootfs")
print(
    "Median of 12 diagnostic blocks. Guest libc phases use the same statically linked scan on both paths."
)
print(
    "| Guest phase | WAL calls | ext4 ms | Legacy WAL directory ms | Docker WAL ms | Paired gap to ext4 ms |"
)
print("|---|---:|---:|---:|---:|---:|")
for key in ("directory", "open", "stat", "read", "close", "other", "total"):
    native = [g["native"][key][1] / 1e6 for g in guest]
    wal = [g["rootfs-wal"][key][1] / 1e6 for g in guest]
    legacy = [g["rootfs-wal-dir-legacy"][key][1] / 1e6 for g in guest]
    calls = median(g["rootfs-wal"][key][0] for g in guest)
    print(
        f"| {key} | {calls:g} | {median(native):.2f} | {median(legacy):.2f} | {median(wal):.2f} | "
        f"{median(b - a for a, b in zip(native, wal)):.2f} |"
    )

print()
print(
    "Inclusive host handler time, with a matched idle Docker boot subtracted per block. "
    "Walk enumerates the tree without opening its files. Backend fetch is nested in READ and READ_IMAGE_BATCH."
)
print("| Host operation | Walk calls | Full scan calls | Walk ms | Full scan ms |")
print("|---|---:|---:|---:|---:|")
for op in (
    "LOOKUP",
    "OPENDIR",
    "READDIR",
    "READDIRPLUS",
    "RELEASEDIR",
    "GETATTR",
    "OPEN",
    "READ",
    "RELEASE",
    "FLUSH",
    "READ_IMMUTABLE_FILE",
    "READ_IMAGE_BATCH",
    "backend_read_into",
):

    def delta(mode, key):
        return median(h[mode][op, key] - h["idle"][op, key] for h in host["rootfs-wal"])

    print(
        f"| {op} | {delta('walk', 'calls'):g} | {delta('scan', 'calls'):g} | "
        f"{delta('walk', 'total_ns') / 1e6:.2f} | {delta('scan', 'total_ns') / 1e6:.2f} |"
    )
sizes = [
    h["scan"]["backend_read_into_bytes", "units"] - h["idle"]["backend_read_into_bytes", "units"]
    for h in host["rootfs-wal"]
]
assert median(sizes) > 0, sizes
print(f"\nBackend delivered {median(sizes):g} bytes per scan above idle.")

print("\n### Directory handle and exhaustion comparison")
print("Matched idle boot subtracted per block.")
print(
    "| Operation | Legacy walk calls | Default walk calls | Legacy full scan calls | Default full scan calls |"
)
print("|---|---:|---:|---:|---:|")
for op in ("OPENDIR", "READDIRPLUS", "RELEASEDIR"):
    legacy = host["rootfs-wal-dir-legacy"]
    current = host["rootfs-wal"]
    counts = [
        median(h[mode][op, "calls"] - h["idle"][op, "calls"] for h in blocks)
        for mode in ("walk", "scan")
        for blocks in (legacy, current)
    ]
    assert counts[0] > counts[1] and counts[2] > counts[3], (op, counts)
    print(f"| {op} | {counts[0]:g} | {counts[1]:g} | {counts[2]:g} | {counts[3]:g} |")

print("\n### Batched and single-file requests")
print("Each count is the median of the full scan minus the matched directory-only walk.")
print("| Arm | READ | READ_IMAGE_BATCH | Files delivered by batches |")
print("|---|---:|---:|---:|")
for arm, blocks in host.items():
    read, batch, delivered = (
        median(h["scan"][key, stat] - h["walk"][key, stat] for h in blocks)
        for key, stat in (
            ("READ", "calls"),
            ("READ_IMAGE_BATCH", "calls"),
            ("image_batch_files", "units"),
        )
    )
    assert (batch > 0) == (arm != "rootfs-wal-unbatched"), (arm, read, batch)
    assert all(
        h["walk"]["READ_IMAGE_BATCH", "calls"] == h["idle"]["READ_IMAGE_BATCH", "calls"]
        for h in blocks
    )
    print(f"| {arm} | {read:g} | {batch:g} | {delivered:g} |")

single = capture(0, "rootfs-wal", "single", host=True)
assert single["READ_IMAGE_BATCH", "calls"] == 0, single
print("\nNo batch requests during directory-only runs or a fresh scan followed by one file read.")
