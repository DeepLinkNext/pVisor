"""B-FS-ENG paired allocations-pressure and repeated repository scans."""

import argparse
import csv
import os
import random
import struct
import subprocess
import sys
from pathlib import Path
from statistics import median

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("--verify-pressure-only", action="store_true")
args = parser.parse_args()
out = Path(os.environ["SCAN_OUTPUT"])
temp = Path(os.environ["RUNNER_TEMP"])
repo = Path(os.environ["SCAN_TREE"])
pressure = repo.with_name("pressure")
pressure.mkdir()
for index in range(4096):
    (pressure / f"{index:04}").write_bytes((index + 1).to_bytes(8, "little") * 4096)

pressure_out = out / "pressure"
pressure_out.mkdir()
context = temp / "scan-pressure-context"
tree = context / "tree"
for directory in ("dev", "proc", "sys", "etc", "run", "tmp"):
    (tree / directory).mkdir(parents=True, exist_ok=True)
subprocess.run(["cp", "-a", pressure, tree / "repo"], check=True)
subprocess.run(["cp", Path(os.environ["SCAN_ROOT"]) / "probe", tree], check=True)
(context / "Dockerfile").write_text('FROM scratch\nCOPY tree/ /\nENTRYPOINT ["/probe"]\n')

common = dict(os.environ, SCAN_CPUS="1", PVISOR_FS_PROFILE="0")
pressure_env = dict(
    common,
    SCAN_TREE=str(pressure),
    SCAN_IMAGE_TAG="scan-pressure:local",
    PVISOR_DOCKER_HOME=str(temp / "scan-pressure-containers"),
    PVISOR_IMAGE_STORE=str(temp / "scan-pressure-images"),
)
for name in ("PVISOR_DOCKER_HOME", "PVISOR_IMAGE_STORE"):
    Path(pressure_env[name]).mkdir(mode=0o700)
subprocess.run(
    [
        os.environ["SCAN_DOCKER"],
        "build",
        "--network",
        "none",
        "-t",
        pressure_env["SCAN_IMAGE_TAG"],
        context,
    ],
    check=True,
    env=pressure_env,
)

launcher = Path(__file__).with_name("wal_scan_launch.py")
arms = ("native", "rootfs-wal-zstd")
rng = random.Random(266)


def run(output, env, arm, operation, sample):
    error_path = output / (sample + ".err")
    with error_path.open("w") as err:
        result = subprocess.run(
            [sys.executable, launcher, arm, operation],
            check=False,
            capture_output=False,
            text=True,
            stdout=subprocess.PIPE,
            stderr=err,
            env=env,
            timeout=90,
        )
    (output / (sample + ".out")).write_text(result.stdout)
    if result.returncode != 0:
        detail = error_path.read_text().strip()
        raise RuntimeError(f"{arm} {operation} exited with status {result.returncode}: {detail}")
    return result.stdout.splitlines()


def verify(output, env, files):
    for arm in arms:
        manifest = run(output, env, arm, "verify", "verify-" + arm)
        assert len(manifest) == 1 and manifest[0].startswith(f"VERIFIED {files} "), manifest
        if arm == "native":
            reference = manifest
        else:
            assert manifest == reference, (reference, manifest)


def compare(output, env, operation, files, size, passes):
    verify(output, env, files)
    samples = {}
    with (output / "scans.tsv").open("w") as stream:
        table = csv.writer(stream, delimiter="\t")
        table.writerow(("block", "arm", "scan", "files", "bytes", "elapsed_ns"))
        for block in range(12):
            for arm in rng.sample(arms, len(arms)):
                lines = run(output, env, arm, operation, f"{block}-{arm}")
                assert len(lines) == passes, lines
                for index, line in enumerate(lines, start=1):
                    kind, count, total, ns = line.split()
                    assert (kind, int(count), int(total)) == ("SCAN", files, size), line
                    result = int(ns)
                    assert result > 0
                    samples[block, arm, index] = result / 1e6
                    table.writerow((block, arm, index, count, total, ns))
                stream.flush()
    for index in range(1, passes + 1):
        ext4, wal = ([samples[block, arm, index] for block in range(12)] for arm in arms)
        delta = [vm - native for native, vm in zip(ext4, wal, strict=True)]
        bootstrap = sorted(median(rng.choices(delta, k=12)) for _ in range(10000))
        print(
            f"| {files} files, scan {index} | {median(ext4):.2f} | {median(wal):.2f} | "
            f"{median(delta):+.2f} [{bootstrap[250]:+.2f}, {bootstrap[9749]:+.2f}] |"
        )


def check_pressure_mapping():
    root = Path(pressure_env["PVISOR_DOCKER_HOME"])
    (artifact,) = (root / "images" / "projections").glob("*/guest-index-v5-zstd-*")
    data = artifact.read_bytes()
    assert data.startswith(b"PVIMETA1")
    nodes, entries = struct.unpack_from("<II", data, 8)
    dirents = 16 + nodes * 64
    strings = dirents + entries * 12

    def children(node):
        first, count = struct.unpack_from("<II", data, 16 + (node - 1) * 64 + 40)
        for index in range(first, first + count):
            child, name, length = struct.unpack_from("<III", data, dirents + index * 12)
            yield data[strings + name : strings + name + length], child

    files = dict(children(dict(children(1))[b"repo"]))
    assert len(files) == 4096, len(files)
    for node in files.values():
        (descriptor,) = struct.unpack_from("<I", data, 16 + (node - 1) * 64 + 60)
        assert descriptor > 0, node
        (length,) = struct.unpack_from("<I", data, descriptor + 4)
        assert length >> 31, node
    assert run(pressure_out, pressure_env, "rootfs-wal-zstd", "idle", "metadata-control") == [
        "IDLE"
    ]
    print("\nAll 4,096 pressure files have a Zstd frame descriptor.")


if args.verify_pressure_only:
    verify(pressure_out, pressure_env, 4096)
    check_pressure_mapping()
    sys.exit(0)

print("### 256 MiB KVM guest pressure scan and repeated repository scan")
print("Paired with native Linux ext4 on the same runner, 12 blocks. Guest has one vCPU.")
print("Each arm begins in a fresh process. The two repository passes share a process and VM.")
print("Host input is warm. Timings exclude boot, image generation and digest verification.")
print("| Workload | Native ext4 ms | WAL Zstd ms | Paired gap ms [95% interval] |")
print("|---|---:|---:|---:|")
compare(pressure_out, pressure_env, "scan", 4096, 128 * 1024 * 1024, 1)
small_out = out / "repeated"
small_out.mkdir()
with (out / "trials.tsv").open() as source:
    ((files, size),) = {
        (int(row["files"]), int(row["bytes"])) for row in csv.DictReader(source, delimiter="\t")
    }
compare(small_out, common, "scan-twice", files, size, 2)
check_pressure_mapping()
