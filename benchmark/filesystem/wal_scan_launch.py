"""Exec one cold-scan arm against its prepared fixture."""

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

driver = os.environ["SCAN_DRIVER"]
os.execv(driver, [driver, str(root), "-", arm, "scan", tree])
