"""B-FS-DIAG first-scan profiles. Formal timing uses separate VMs."""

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
    (expected,) = {
        (int(row["files"]), int(row["bytes"])) for row in csv.DictReader(stream, delimiter="\t")
    }

mapped_arm = "rootfs-wal"
blob_arm = "rootfs-wal-blobs"
blob_pages_arm = "rootfs-wal-blobs-page-cache"
legacy_arm = "rootfs-wal-legacy"
legacy_dir = "rootfs-wal-dir-legacy"
unbatched = "rootfs-wal-unbatched"
metadata = ("LOOKUP", "GETATTR", "OPENDIR", "READDIR", "READDIRPLUS", "RELEASEDIR", "READLINK")
profile_components = ("virtio-fs-protocol", "virtio-fs-overlay", "virtio-fs-dispatch")


def phases(lines, scan):
    counters = {
        key: (int(count), int(ns))
        for _, key, count, ns in (line.split() for line in lines if line.startswith("PHASE "))
    }
    assert set(counters) == {"directory", "open", "stat", "read", "close"}
    assert counters["directory"][0] > expected[0]
    for key in ("open", "stat", "close"):
        assert counters[key][0] == expected[0], (key, counters)
    assert counters["read"][0] >= expected[0]
    total = int(scan[3])
    counters["other"] = (1, total - sum(ns for _, ns in counters.values()))
    assert counters["other"][1] >= 0
    counters["total"] = (1, total)
    (cpu,) = [int(line.split()[1]) for line in lines if line.startswith("READ_CPU ")]
    counters["read_cpu"] = (counters["read"][0], cpu)
    return counters


def host_profiles(path):
    started = set()
    final = {}
    for line in path.read_text().splitlines():
        prefix, _, body = line.partition(" ")
        if prefix not in {"pvisor-fs-profile", "pvisor-fs-profile-start"}:
            continue
        record = json.loads(body)
        component = record["component"]
        if component not in profile_components:
            continue
        owner = component, record["pid"], record["instance"]
        if prefix.endswith("-start"):
            started.add(owner)
        elif record["final_record"]:
            assert owner not in final, (path, owner)
            final[owner] = record["measurements"]
    assert started == final.keys(), (path, started, final.keys())
    assert {component for component, _, _ in final} == set(profile_components), path

    result = Counter()
    for component in ("virtio-fs-protocol", "virtio-fs-dispatch"):
        (lower,) = [
            values
            for (kind, _, _), values in final.items()
            if kind == component and values.get("root_image_lower", {}).get("units") == 1
        ]
        for op, value in lower.items():
            if op != "root_image_lower":
                for stat in ("calls", "total_ns", "units"):
                    result[op, stat] = value[stat]

    for (component, _, _), values in final.items():
        if component != "virtio-fs-overlay":
            continue
        for op, value in values.items():
            if op.startswith(("backend_read_into", "image_object_")):
                for stat in ("calls", "total_ns", "units"):
                    result[op, stat] += value[stat]
    return result


def capture(block, arm, mode, host=False):
    stem = logs / f"{block}-{arm}-{mode}"
    env = dict(os.environ, PVISOR_FS_PROFILE="1" if host else "0")
    with stem.with_suffix(".err").open("w") as err:
        output = subprocess.check_output(
            [sys.executable, launcher, arm, mode], env=env, stderr=err, text=True, timeout=90
        )
    stem.with_suffix(".out").write_text(output)
    lines = output.strip().splitlines()
    operation = mode.removeprefix("phases-")
    guest = None
    if operation == "walk":
        assert lines == [f"WALK {expected[0]}"], output
    elif operation == "idle":
        assert lines == ["IDLE"], output
    elif operation == "single":
        (single,) = lines
        kind, size = single.split()
        assert kind == "SINGLE" and 0 < int(size) <= 4096, output
    else:
        (scan,) = [line.split() for line in lines if line.startswith("SCAN ")]
        assert tuple(map(int, scan[1:3])) == expected, output
        if mode == "phases":
            guest = phases(lines, scan)
    return guest, host_profiles(stem.with_suffix(".err")) if host else None


guest = []
mapped = []
blobs = {arm: [] for arm in (blob_arm, blob_pages_arm)}
legacy = {arm: [] for arm in (legacy_arm, legacy_dir, unbatched)}
phase_orders = list(itertools.permutations(("native", mapped_arm, legacy_dir)))
mapped_orders = list(itertools.permutations(("phases-idle", "phases-walk", "phases")))
legacy_orders = list(itertools.permutations(legacy))
legacy_modes = list(itertools.permutations(("idle", "walk", "scan")))
for i in range(12):
    phase_block = {}
    mapped_block = {}
    for arm in phase_orders[i % len(phase_orders)]:
        if arm != mapped_arm:
            phase_block[arm] = capture(i, arm, "phases")[0]
            continue
        for mode in mapped_orders[i % len(mapped_orders)]:
            timings, counters = capture(i, arm, mode, host=True)
            if mode == "phases":
                phase_block[arm] = timings
                mapped_block["scan"] = counters
            else:
                mapped_block[mode.removeprefix("phases-")] = counters
    guest.append(phase_block)
    mapped.append(mapped_block)
    modes = ("walk", "scan") if i % 2 == 0 else ("scan", "walk")
    for arm in blobs if i % 2 == 0 else reversed(blobs):
        block = {}
        for mode in modes:
            phase, block[mode] = capture(
                i, arm, "phases" if mode == "scan" else "phases-walk", host=True
            )
            if mode == "scan":
                phase_block[arm] = phase
        blobs[arm].append(block)
    for arm in legacy_orders[i % len(legacy_orders)]:
        legacy[arm].append(
            {
                mode: capture(i, arm, mode, host=True)[1]
                for mode in legacy_modes[i % len(legacy_modes)]
            }
        )

print("### First scan in the mapped-image Docker WAL rootfs")
print(
    "Medians of 12 diagnostic blocks. Guest phases and mapped host clocks come from the same scan."
)
print(
    "| Guest phase | WAL calls | Native ext4 ms | Legacy directory ms | Mapped WAL ms | Paired gap ms |"
)
print("|---|---:|---:|---:|---:|---:|")
for key in ("directory", "open", "stat", "read", "read_cpu", "close", "other", "total"):
    native = [block["native"][key][1] / 1e6 for block in guest]
    wal = [block[mapped_arm][key][1] / 1e6 for block in guest]
    old = [block[legacy_dir][key][1] / 1e6 for block in guest]
    calls = median(block[mapped_arm][key][0] for block in guest)
    print(
        f"| {key} | {calls:g} | {median(native):.2f} | {median(old):.2f} | {median(wal):.2f} | "
        f"{median(w - n for n, w in zip(native, wal, strict=True)):.2f} |"
    )

for block in (*mapped, *blobs[blob_arm], *blobs[blob_pages_arm]):
    for counters in block.values():
        assert all(counters[op, "calls"] == 0 for op in (*metadata, "OPEN", "RELEASE")), counters
        assert counters["READ_IMAGE_BATCH", "calls"] == 0, counters
        assert counters["image_object_read", "calls"] == counters["READ", "calls"], counters
        assert counters["read_publish", "calls"] == counters["READ", "calls"], counters

print("\nAll image-lower metadata, OPEN and RELEASE counts are zero across all mapped profiles.")
print("| Image-lower quantity | Full VM | Full scan minus directory walk |")
print("|---|---:|---:|")
for key, stat in (
    ("READ", "calls"),
    ("image_object_read_bytes", "units"),
    ("image_object_one_page_reads", "units"),
    ("image_object_short_first_pages", "units"),
):
    full = [block["scan"][key, stat] for block in mapped]
    delta = [block["scan"][key, stat] - block["walk"][key, stat] for block in mapped]
    if key == "image_object_read_bytes":
        assert all(value >= expected[1] for value in delta), (expected, delta)
    print(f"| {key} | {median(full):g} | {median(delta):g} |")

print("\n### Mapped blobs and object reads")
print("Each scan uses a fresh VM. Subtract the matching directory walk to exclude startup reads.")
print("| Arm | Full VM READ | Scan READ | Scan object bytes |")
print("|---|---:|---:|---:|")
for arm, blocks in ((mapped_arm, mapped), *blobs.items()):
    full = median(b["scan"]["READ", "calls"] for b in blocks)
    requests = median(b["scan"]["READ", "calls"] - b["walk"]["READ", "calls"] for b in blocks)
    size = median(
        b["scan"]["image_object_read_bytes", "units"]
        - b["walk"]["image_object_read_bytes", "units"]
        for b in blocks
    )
    print(f"| {arm} | {full:g} | {requests:g} | {size:g} |")
for off, on in zip(mapped, blobs[blob_arm], strict=True):
    for op, stat in (("READ", "calls"), ("image_object_read_bytes", "units")):
        assert (
            0
            <= on["scan"][op, stat] - on["walk"][op, stat]
            < (off["scan"][op, stat] - off["walk"][op, stat])
        ), (op, stat, off, on)

print("\n### Buffered read from decoded frames")
print("| Guest phase | Native ext4 ms | Blob page cache ms | Blob direct ms | Paired savings ms |")
print("|---|---:|---:|---:|---:|")
for key in ("directory", "open", "stat", "read", "read_cpu", "close", "other", "total"):
    ext4 = [block["native"][key][1] / 1e6 for block in guest]
    pages = [block[blob_pages_arm][key][1] / 1e6 for block in guest]
    direct = [block[blob_arm][key][1] / 1e6 for block in guest]
    savings = median(p - d for p, d in zip(pages, direct, strict=True))
    print(
        f"| {key} | {median(ext4):.2f} | {median(pages):.2f} | {median(direct):.2f} | {savings:+.2f} |"
    )

print("\n### Mapped read latency")
print("READ spans include image object lookup, data retrieval and copying into the reply.")
print(
    "The residual includes guest page handling, virtio notification and scheduling. Thread CPU is guest-accounted."
)
print("| Clock | Full scan minus directory walk ms |")
print("|---|---:|")
read_cost = []
for block, phase in zip(mapped, guest, strict=True):
    active = block["scan"]
    idle = block["walk"]
    read = active["READ", "total_ns"] - idle["READ", "total_ns"]
    data = active["image_object_read", "total_ns"] - idle["image_object_read", "total_ns"]
    copy = (
        active["image_object_reply_copy", "total_ns"] - idle["image_object_reply_copy", "total_ns"]
    )
    publish = active["read_publish", "total_ns"] - idle["read_publish", "total_ns"]
    wal_read = phase[mapped_arm]["read"][1]
    read_cost.append((data - copy, copy, read - data, publish, wal_read - read - publish))
for name, values in zip(
    (
        "Object lookup and source",
        "Reply buffer copy",
        "Other host READ handling",
        "Used-ring publication and interrupt",
        "Guest read wall outside measured host work",
    ),
    zip(*read_cost, strict=True),
    strict=True,
):
    print(f"| {name} | {median(values) / 1e6:.2f} |")

print("\n### Previous virtio-fs lower")
print(
    "Matched idle boot subtracted per block. Each control changes one option on the previous lower."
)
sizes = [
    block["scan"]["backend_read_into_bytes", "units"]
    - block["idle"]["backend_read_into_bytes", "units"]
    for block in legacy[legacy_arm]
]
assert median(sizes) > 0, sizes
print(f"Previous lower delivered {median(sizes):g} bytes above idle.")
print(
    "| Operation | Legacy walk calls | Default walk calls | Legacy full scan calls | Default full scan calls |"
)
print("|---|---:|---:|---:|---:|")
for op in ("OPENDIR", "READDIRPLUS", "RELEASEDIR"):
    counts = [
        median(block[mode][op, "calls"] - block["idle"][op, "calls"] for block in legacy[arm])
        for mode in ("walk", "scan")
        for arm in (legacy_dir, legacy_arm)
    ]
    assert counts[0] > counts[1] and counts[2] > counts[3], (op, counts)
    print(f"| {op} | {counts[0]:g} | {counts[1]:g} | {counts[2]:g} | {counts[3]:g} |")

print("\n| Previous-lower arm | READ | READ_IMAGE_BATCH | Files delivered by batches |")
print("|---|---:|---:|---:|")
for arm, blocks in legacy.items():
    read, batch, delivered = (
        median(block["scan"][key, stat] - block["walk"][key, stat] for block in blocks)
        for key, stat in (
            ("READ", "calls"),
            ("READ_IMAGE_BATCH", "calls"),
            ("image_batch_files", "units"),
        )
    )
    assert (batch > 0) == (arm != unbatched), (arm, read, batch)
    assert all(
        block["walk"]["READ_IMAGE_BATCH", "calls"] == block["idle"]["READ_IMAGE_BATCH", "calls"]
        for block in blocks
    )
    print(f"| {arm} | {read:g} | {batch:g} | {delivered:g} |")

_, single = capture(0, legacy_arm, "single", host=True)
assert single["READ_IMAGE_BATCH", "calls"] == 0, single
print("\nPrevious lower issues no batch after a directory walk followed by a single read.")
