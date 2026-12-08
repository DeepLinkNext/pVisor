"""Exec one cold-scan arm against its prepared fixture."""

import os
import sys
from pathlib import Path

arm = sys.argv[1]
operation = sys.argv[2] if len(sys.argv) > 2 else "scan"
probe = "probe-phases" if operation == "phases" else "probe"
if operation == "phases":
    operation = "scan"
root = Path(os.environ["SCAN_ROOT"])
tree = os.environ["SCAN_TREE"]
if arm == "native":
    os.chdir(tree)
    os.execv(root / probe, [probe, arm, operation])
if arm in ("rootfs-control", "rootfs-wal", "rootfs-wal-unbatched", "rootfs-wal-dir-legacy"):
    cli = os.environ["SCAN_DOCKER_CONTROL" if arm == "rootfs-control" else "SCAN_DOCKER"]
    args = [cli, "run", "--rm", "--cpus", "2", "--memory", "256m", "--network", "none"]
    if probe == "probe-phases":
        args.extend(["--entrypoint", "/probe-phases"])
    if arm == "rootfs-wal-unbatched":
        os.environ["PVISOR_VM_FS_IMAGE_BATCH_READ"] = "0"
        arm = "rootfs-wal"
    if arm == "rootfs-wal-dir-legacy":
        os.environ["PVISOR_VM_FS_IMAGE_DIR_EOF"] = "0"
        arm = "rootfs-wal"
    os.execv(cli, [*args, "scan-repo:local", arm, operation])
if arm != "vfs-control":
    raise ValueError(arm)

driver = os.environ["SCAN_DRIVER"]
os.execv(driver, [driver, str(root), "-", arm, operation, tree])
