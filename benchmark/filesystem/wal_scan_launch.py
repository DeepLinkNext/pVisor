"""Exec one cold-scan arm against its prepared fixture."""

import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

arm = sys.argv[1]
operation = sys.argv[2] if len(sys.argv) > 2 else "scan"
probe = "probe"
if operation == "phases" or operation.startswith("phases-"):
    probe = "probe-phases"
    operation = operation.removeprefix("phases-") if operation != "phases" else "scan"
root = Path(os.environ["SCAN_ROOT"])
tree = os.environ["SCAN_TREE"]
if arm == "native":
    if operation == "zlib-build":
        with tempfile.TemporaryDirectory(prefix=".wal-zlib-build-", dir=Path(tree).parent) as temp:
            work = Path(temp) / "repo"
            shutil.copytree(tree, work, ignore=shutil.ignore_patterns(".git", "*.o", "libz.a"))
            result = subprocess.run(
                [str(root / probe), arm, operation], cwd=work, capture_output=True, text=True
            )
            sys.stdout.write(result.stdout)
            sys.stderr.write(result.stderr)
            sys.exit(result.returncode)
    os.chdir(tree)
    os.execv(root / probe, [probe, arm, operation])
docker_arms = {
    "rootfs-control": "SCAN_DOCKER_CONTROL",
    "rootfs-wal": "SCAN_DOCKER",
    "rootfs-wal-zstd": "SCAN_DOCKER",
    "rootfs-wal-legacy": "SCAN_DOCKER_LEGACY",
    "rootfs-wal-unbatched": "SCAN_DOCKER_LEGACY",
    "rootfs-wal-dir-legacy": "SCAN_DOCKER_LEGACY",
}
if arm in docker_arms:
    cli = os.environ[docker_arms[arm]]
    os.environ.pop("PVISOR_TEST_FS_DEVICE", None)
    os.environ["PVISOR_EXPERIMENTAL_IMAGE_ZSTD"] = "1" if arm == "rootfs-wal-zstd" else "0"
    cpus = os.environ.get("SCAN_CPUS", "2")
    tag = os.environ.get("SCAN_IMAGE_TAG", "scan-repo:local")
    memory = "512m" if operation == "zlib-build" else "256m"
    args = [cli, "run", "--rm", "--cpus", cpus, "--memory", memory, "--network", "none"]
    if operation == "zlib-build":
        for mount in ("/usr", "/lib", "/lib64", "/bin"):
            args.extend(["-v", f"{mount}:{mount}:ro"])
    if probe == "probe-phases":
        args.extend(["--entrypoint", "/probe-phases"])
    elif operation == "zlib-build":
        args.extend(["--entrypoint", "/probe"])
    if arm == "rootfs-wal-unbatched":
        os.environ["PVISOR_TEST_FS_DEVICE"] = "no-batch"
    if arm == "rootfs-wal-dir-legacy":
        os.environ["PVISOR_TEST_FS_DEVICE"] = "no-dir-eof"
    if operation == "zlib-build":
        tag = os.environ.get("SCAN_BUILD_IMAGE_TAG", tag)
    os.execv(cli, [*args, tag, arm, operation])
if arm != "vfs-control":
    raise ValueError(arm)

driver = os.environ["SCAN_DRIVER"]
os.execv(driver, [driver, str(root), tree, operation])
