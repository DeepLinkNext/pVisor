"""B-MEMORY-SCALE: check recorded Docker ownership, limits and native exits."""

import json
import os
from pathlib import Path

from scanner_evidence import digest
from tree_evidence import tree_manifest


def group_pids(group):
    """Read the entire owned cgroup subtree, including Docker systemd scopes."""
    found = set()
    for directory, _dirs, _files in os.walk(group):
        try:
            found.update(int(pid) for pid in (Path(directory) / "cgroup.procs").read_text().split())
        except FileNotFoundError:
            continue
    return sorted(found)


def belongs(cgroup_text, relative):
    entries = [line[3:] for line in cgroup_text.splitlines() if line.startswith("0::")]
    return len(entries) == 1 and (entries[0] == relative or entries[0].startswith(relative + "/"))


def verify_inputs(root, receipt):
    if any(digest(root / name) != value for name, value in receipt["hashes"].items()):
        raise ValueError("frozen Docker inputs changed")
    if tree_manifest(root / "seed") != json.loads((root / "seed-manifest.json").read_text()):
        raise ValueError("frozen Docker image-store seed changed")
    for name, value in receipt["runtime_sha256"].items():
        if digest(Path(name)) != value:
            raise ValueError("Docker runtime binary changed")


def validate_case(raw, cfg, root):
    """Require actual container identity, leaf limits and complete runtime scope."""
    receipt = json.loads((Path(cfg["docker_inputs"]) / "receipt.json").read_text())
    if raw.get("docker_image_id") != receipt["image_id"]:
        raise ValueError("Docker image identity mismatch")
    info = raw.get("docker_info", {})
    if (
        info.get("CgroupDriver") != "systemd"
        or info.get("CgroupVersion") != "2"
        or info.get("Driver") != "overlayfs"
        or "name=rootless" not in info.get("SecurityOptions", [])
    ):
        raise ValueError("Docker engine capabilities missing")
    group = cfg["accounting_group"]
    pids = []
    for n in range(1, 5):
        item = json.loads((root / f"docker-{n}-created.json").read_text())
        host = item["HostConfig"]
        if (
            item["Image"] != receipt["image_id"]
            or not item["State"]["Running"]
            or host["CgroupParent"] != cfg["docker_slice"]
            or host["Memory"] != 256 * 1024**2
            or host["MemorySwap"] != 256 * 1024**2
            or host["NanoCpus"] != 10**9
            or host["PidsLimit"] != 16
            or not host["ReadonlyRootfs"]
            or host["NetworkMode"] != "none"
            or host["CapDrop"] != ["ALL"]
            or not any(s.startswith("no-new-privileges") for s in host["SecurityOpt"])
            or item["Config"]["Cmd"][0] != "/memory-init"
        ):
            raise ValueError("Docker installed container configuration mismatch")
        pids.append(item["State"]["Pid"])
        exited = json.loads((root / ("docker-" + item["Id"] + "-exit.json")).read_text())
        if (
            exited["Id"] != item["Id"]
            or exited["State"]["Running"]
            or exited["State"]["OOMKilled"]
            or exited["State"]["ExitCode"] != 0
        ):
            raise ValueError("Docker native exit missing")
    for phase in [raw["before"], *raw["phases"], raw["after"]]:
        if phase["cgroup"] != group:
            raise ValueError("Docker accounting escaped full slice")
        if phase in raw["phases"]:
            if phase["guest_pids"] != pids:
                raise ValueError("Docker host PID/inspection mismatch")
            if not {"dockerd", "containerd"} <= {p["comm"] for p in phase["processes"]}:
                raise ValueError("Docker runtime omitted from group accounting")
            processes = {p["pid"]: p for p in phase["processes"]}
            for pid in pids:
                limits = processes[pid].get("container_limits", {})
                quota = limits.get("cpu.max", "").split()
                if (
                    limits.get("memory.max") != str(256 * 1024**2)
                    or limits.get("memory.swap.max") != "0"
                    or limits.get("memory.swap.current") != "0"
                    or limits.get("pids.max") != "16"
                    or len(quota) != 2
                    or quota[0] != quota[1]
                ):
                    raise ValueError("Docker actual leaf resource limits mismatch")
    if json.loads((root / "docker-cleanup.json").read_text())["errors"]:
        raise ValueError("Docker cleanup incomplete")
