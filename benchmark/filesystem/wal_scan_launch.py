"""Exec one Linux cold-scan arm, passing a fresh sealed WAL window to the VMM."""

import fcntl
import os
import sys
from pathlib import Path

arm = sys.argv[1]
root = Path(os.environ["SCAN_ROOT"])
tree = os.environ["SCAN_TREE"]
if arm == "native":
    os.execv(root / "probe", ["probe", arm, tree])
if arm not in ("vfs-control", "vfs-wal"):
    raise ValueError(arm)

fd = os.memfd_create("wal-scan", os.MFD_ALLOW_SEALING)
os.ftruncate(fd, 4096 + 1048576)
fcntl.fcntl(fd, fcntl.F_ADD_SEALS, fcntl.F_SEAL_GROW | fcntl.F_SEAL_SHRINK | fcntl.F_SEAL_SEAL)
os.set_inheritable(fd, True)
os.environ["PVISOR_DIAG_NATIVE_WAL_WINDOW"] = f"/proc/self/fd/{fd}"
if arm == "vfs-wal":
    os.environ["PVISOR_DIAG_NATIVE_WAL_STAGE"] = "41,31,checkpoint"
else:
    os.environ.pop("PVISOR_DIAG_NATIVE_WAL_STAGE", None)
driver = os.environ["SCAN_DRIVER"]
os.execv(driver, [driver, str(root), "-", arm, "scan", tree])
