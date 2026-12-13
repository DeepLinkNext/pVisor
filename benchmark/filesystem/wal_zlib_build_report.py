"""Report paired incremental zlib build clocks from the B-FS-ENG CI cohort."""

import csv
import os
import statistics
from pathlib import Path

output = Path(os.environ["SCAN_OUTPUT"])
arms = ("native", "rootfs-control", "rootfs-wal-zstd")
rows = list(csv.DictReader((output / "zlib-build-trials.tsv").open(), delimiter="\t"))
times = {arm: {} for arm in arms}
expected_blocks = set(range(1, 25))
for arm in arms:
    samples = [row for row in rows if row["arm"] == arm and int(row["block"]) > 0]
    assert len(samples) == 24, (arm, len(samples))
    times[arm] = {int(row["block"]): int(row["elapsed_ns"]) / 1e6 for row in samples}
    assert times[arm].keys() == expected_blocks, (arm, times[arm].keys())

labels = {
    "native": "Linux + ext4",
    "rootfs-control": "RNGK ordinary rootfs stage",
    "rootfs-wal-zstd": "RNGK WAL rootfs stage",
}
print("### RNGK zlib incremental build: three-way CI comparison")
print()
print(
    "24 rotated paired blocks; guest make + compile + archive clock, excluding VM startup and priming build."
)
print()
print("| Arm | Valid blocks | Median ms | Range ms |")
print("|---|---:|---:|---:|")
for arm in arms:
    values = list(times[arm].values())
    print(
        f"| {labels[arm]} | {len(values)} | {statistics.median(values):.2f} "
        f"| {min(values):.2f}–{max(values):.2f} |"
    )
print()
print("| Paired difference | Median ms |")
print("|---|---:|")
for arm in ("rootfs-control", "rootfs-wal-zstd"):
    delta = [times[arm][block] - times["native"][block] for block in expected_blocks]
    print(f"| {labels[arm]} − Linux + ext4 | {statistics.median(delta):+.2f} |")
delta = [
    times["rootfs-wal-zstd"][block] - times["rootfs-control"][block] for block in expected_blocks
]
print(f"| RNGK WAL − ordinary rootfs stage | {statistics.median(delta):+.2f} |")
