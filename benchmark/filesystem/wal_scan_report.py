"""Summarize raw scan blocks and independent Linux open diagnostics."""

import csv
import os
import re
import statistics
from pathlib import Path

out = Path(os.environ["SCAN_OUTPUT"])
tree = Path(os.environ["SCAN_TREE"])
rows = list(csv.DictReader((out / "trials.tsv").read_text().splitlines(), delimiter="\t"))
print("### Linux x86_64 repository first scan")
print()
print(f"Fixture entries including Git metadata: {(out / 'entries.txt').read_text().strip()}.")
print("Guest/application clock, fresh VM per scan, warm host input. Block 0 is warmup.")
print("Native ext4 runs directly on the runner. VM arms use two vCPUs and 256 MiB.")
print()
print(
    "Docker arms scan /repo in the same immutable image; the control bundle omits root-stage WAL admission."
)
print("The directory and unbatched controls use the previous virtio-fs image lower.")
print()
print("| Arm | Scans | Files | Bytes | Median ms |")
print("|---|---:|---:|---:|---:|")
times = {}
for arm in (
    "native",
    "vfs-control",
    "rootfs-control",
    "rootfs-wal-dir-legacy",
    "rootfs-wal-unbatched",
    "rootfs-wal",
    "rootfs-wal-blobs",
    "rootfs-wal-blobs-page-cache",
):
    samples = [row for row in rows if row["arm"] == arm and int(row["block"]) > 0]
    assert len(samples) == 24
    times[arm] = {int(s["block"]): int(s["elapsed_ns"]) / 1e6 for s in samples}
    assert times[arm].keys() == set(range(1, 25))
    ms = statistics.median(times[arm].values())
    print(f"| {arm} | {len(samples)} | {samples[0]['files']} | {samples[0]['bytes']} | {ms:.2f} |")
print()
print("| Default Docker WAL rootfs minus comparison | Median paired difference (ms) |")
print("|---|---:|")
for arm in ("rootfs-control", "rootfs-wal-dir-legacy", "rootfs-wal-unbatched", "native"):
    delta = [ms - times[arm][block] for block, ms in times["rootfs-wal"].items()]
    print(f"| {arm} | {statistics.median(delta):+.2f} |")
print("\n| Docker WAL with mapped blobs minus comparison | Median paired difference (ms) |")
print("|---|---:|")
for arm in ("rootfs-wal-blobs-page-cache", "rootfs-wal", "native"):
    delta = [ms - times[arm][block] for block, ms in times["rootfs-wal-blobs"].items()]
    print(f"| {arm} | {statistics.median(delta):+.2f} |")
print()
print(
    "Separate strace runs for native ext4 and plain virtio-fs, restricted to regular files under the fixture."
)
print("Each wall time merges overlapping successful calls of the same type over the invocation.")
print()
print("| Arm | Operation | Calls | Distinct files | Traced wall ms |")
print("|---|---|---:|---:|---:|")
open_call = re.compile(r"^(\d+\.\d+) open(?:at)?\(.*\)\s+= \d+<([^>]+)>\s+<(\d+\.\d+)>$")
read_call = re.compile(
    r"^(\d+\.\d+) (?:read|readv|pread64|preadv|preadv2)\(\d+<([^>]+)>,.*\)\s+= \d+\s+<(\d+\.\d+)>$"
)
for arm in ("native", "vfs-control"):
    spans = {"open": [], "read": []}
    files = {"open": set(), "read": set()}
    for trace in out.glob(f"trace-{arm}.*"):
        for line in trace.read_text(errors="replace").splitlines():
            match = read_call.match(line)
            op = "read"
            if not match:
                if "O_RDONLY" not in line or "O_PATH" in line or "O_DIRECTORY" in line:
                    continue
                match = open_call.match(line)
                op = "open"
            if match:
                start, name, duration = match.groups()
                path = Path(name)
                if path.is_relative_to(tree) and path.is_file():
                    spans[op].append((float(start), float(start) + float(duration)))
                    files[op].add(name)
    for op, intervals in spans.items():
        assert intervals, f"no fixture {op} calls in {arm} trace"
        end = total = 0.0
        for left, right in sorted(intervals):
            total += max(0, right - max(left, end))
            end = max(end, right)
        print(f"| {arm} | {op} | {len(intervals)} | {len(files[op])} | {1000 * total:.2f} |")
