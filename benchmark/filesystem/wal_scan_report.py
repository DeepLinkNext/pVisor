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
print("Guest/application clock, fresh VM per scan, warm host input. Block 0 is warmup.")
print("Native ext4 runs directly on the runner. VM arms use two vCPUs and 256 MiB.")
print()
print("| Arm | Scans | Files | Bytes | Median ms |")
print("|---|---:|---:|---:|---:|")
for arm in ("native", "vfs-control", "vfs-wal"):
    samples = [row for row in rows if row["arm"] == arm and int(row["block"]) > 0]
    assert len(samples) >= 12
    ms = statistics.median(int(s["elapsed_ns"]) for s in samples) / 1e6
    print(f"| {arm} | {len(samples)} | {samples[0]['files']} | {samples[0]['bytes']} | {ms:.2f} |")
print()
print("Separate strace runs, successful read-only open/openat on fixture regular files across the invocation.")
print("The traced interval includes scheduling and tracer overhead. Overlapping intervals count once.")
print()
print("| Arm | Opens | Distinct files | Wall time inside open/openat (ms) |")
print("|---|---:|---:|---:|")
pattern = re.compile(r"^(\d+\.\d+) open(?:at)?\(.*\)\s+= \d+<([^>]+)>\s+<(\d+\.\d+)>$")
for arm in ("native", "vfs-control", "vfs-wal"):
    spans = []
    files = set()
    for trace in out.glob(f"trace-{arm}.*"):
        for line in trace.read_text(errors="replace").splitlines():
            if "O_RDONLY" not in line or "O_PATH" in line or "O_DIRECTORY" in line:
                continue
            match = pattern.match(line)
            if match:
                start, name, duration = match.groups()
                path = Path(name)
                if path.is_relative_to(tree) and path.is_file():
                    spans.append((float(start), float(start) + float(duration)))
                    files.add(name)
    assert spans, f"no fixture opens in {arm} trace"
    end = total = 0.0
    for left, right in sorted(spans):
        total += max(0, right - max(left, end))
        end = max(end, right)
    print(f"| {arm} | {len(spans)} | {len(files)} | {1000 * total:.2f} |")
