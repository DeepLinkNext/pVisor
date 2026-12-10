"""B-FS-DIAG generation timing on a warm Image Pack, without a guest scan."""

import csv
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from statistics import median
from time import perf_counter_ns

output = Path(os.environ["SCAN_OUTPUT"])
store = Path(os.environ["PVISOR_DOCKER_HOME"])
assert store.parent == Path(os.environ["RUNNER_TEMP"]), store
assert store.name in {"scan-containers", "scan-pressure-containers"}, store
launcher = Path(__file__).with_name("wal_scan_launch.py")
arms = ("rootfs-wal", "rootfs-wal-blobs")
paths = {}
revisions = set()
for path in (store / "images" / "projections").glob("*/guest-index-v*-*"):
    match = re.fullmatch(r"guest-index-(v2|v3-blobs)-([0-9a-f]{64})", path.name)
    if match:
        arm = arms[match[1] == "v3-blobs"]
        assert arm not in paths and path.is_file() and not path.is_symlink(), path
        paths[arm] = path
        revisions.add(match[2])
assert paths.keys() == set(arms) and len(revisions) == 1, paths

samples = {arm: [] for arm in arms}
env = dict(os.environ, PVISOR_FS_PROFILE="1")
with (output / "index-build.tsv").open("w") as stream:
    table = csv.writer(stream, delimiter="\t")
    table.writerow(
        (
            "block",
            "arm",
            "generation_ns",
            "pack_frames_ns",
            "transcode_frames_ns",
            "mapped_bytes",
            "wall_ns",
        )
    )
    for block in range(8):
        for arm in arms if block % 2 == 0 else reversed(arms):
            # Remove only this runner's previously verified artifact. Keep the Image Pack warm.
            path = paths[arm]
            path.unlink()
            log = output / f"index-{block}-{arm}.err"
            started = perf_counter_ns()
            with log.open("w") as err:
                result = subprocess.check_output(
                    [sys.executable, launcher, arm, "idle"],
                    env=env,
                    stderr=err,
                    text=True,
                    timeout=90,
                )
            wall = perf_counter_ns() - started
            assert result.strip() == "IDLE" and path.is_file(), (result, path)
            (profile,) = [
                r["measurements"]
                for line in log.read_text().splitlines()
                if line.startswith("pvisor-fs-profile ")
                and (r := json.loads(line.partition(" ")[2]))["component"] == "image-index-build"
                and r["final_record"]
            ]
            generation = profile["generate"]
            assert generation["calls"] == 1
            packed = profile.get("pack_frames", {}).get("total_ns", 0)
            assert (packed > 0) == (arm == "rootfs-wal-blobs")
            transcode = profile.get("transcode_frames", {}).get("total_ns", 0)
            assert (transcode > 0) == (arm == "rootfs-wal-blobs") and transcode <= packed
            mapped = profile["mapped_bytes"]["units"]
            assert 0 < mapped < path.stat().st_size
            sample = (generation["total_ns"], packed, transcode, mapped, wall)
            table.writerow((block, arm, *sample))
            stream.flush()
            samples[arm].append(sample)

print("### First host generation of the mapped image artifact")
print("Eight paired blocks with a warm Image Pack and a missing mapping artifact.")
print("Generation includes index construction, file sync and publication. The guest exits at IDLE.")
print(
    "| Arm | Generation ms | Frame preparation ms | Zstd to LZ4 ms | Mapped bytes | CLI wall ms |"
)
print("|---|---:|---:|---:|---:|---:|")
for arm, rows in samples.items():
    generation, packed, transcode, mapped, wall = [
        median(column) for column in zip(*rows, strict=True)
    ]
    print(
        f"| {arm} | {generation / 1e6:.2f} | {packed / 1e6:.2f} | {transcode / 1e6:.2f} | {mapped:.0f} | {wall / 1e6:.2f} |"
    )
delta = median(on[0] - off[0] for off, on in zip(*samples.values(), strict=True))
print(f"\nPaired extra generation time with mapped blobs: {delta / 1e6:+.2f} ms.")
