"""Read-only, conservative evidence of target library pages shared across VMs.

Only present/file pagemap bits are used, never PFNs. A mapping is evidence only
if its inode/offset and file PTE survive rechecking and its canonical bytes match
one unique prepared payload page in full. Counts describe observed file sharing,
not net saved memory. Run outside the product cgroup, after timed first readback.
"""

import ctypes
import hashlib
import json
import mmap
import os
from pathlib import Path

from scanner_evidence import digest

PAGE = 4096
PRESENT_FILE = (1 << 63) | (1 << 61)
VARIANTS = {
    "firecracker-block": ("firecracker", "block", None),
    "docker-rootless-library": ("docker-rootless", "rootfs", None),
    "pvisor-rootfs-off": ("pvisor-off", "rootfs", None),
    "pvisor-rootfs-ksm": ("pvisor-ksm", "rootfs", None),
    "pvisor-rootfs-physical-no-hints": ("pvisor-physical", "rootfs", "0"),
    "pvisor-rootfs-physical-hints": ("pvisor-physical", "rootfs", "1"),
    "pvisor-dax": ("pvisor-off", "dax", None),
}


def details(cfg):
    arm, mode, hints = VARIANTS[cfg["library_variant"]]
    if cfg["arm"] != arm or cfg["pattern"] != "random-shared":
        raise ValueError("library variant/arm/payload mismatch")
    return mode, hints


def identity(path):
    stat = Path(path).stat()
    return stat.st_dev, stat.st_ino


def mapping_identity(source, metadata):
    """Calibrate maps' device/inode/path using a mapping of the pinned FD.

    Some filesystems expose different device numbers through stat and maps.
    Never guess that translation or fall back to inode-only matching. The
    observer maps one page without touching its bytes or consulting map_files.
    """
    if metadata.st_size <= 0:
        raise ValueError("canonical backing must be nonempty")
    with mmap.mmap(source.fileno(), min(PAGE, metadata.st_size), access=mmap.ACCESS_COPY) as view:
        probe = ctypes.c_ubyte.from_buffer(view)
        address = ctypes.addressof(probe)
        del probe
        with open("/proc/self/maps") as maps:
            for line in maps:
                words = line.split(maxsplit=5)
                low, high = (int(x, 16) for x in words[0].split("-"))
                if not low <= address < high:
                    continue
                if (
                    len(words) != 6
                    or int(words[4]) != metadata.st_ino
                    or int(words[2], 16) + address - low != 0
                ):
                    raise ValueError("canonical FD mapping identity is ambiguous")
                major, minor = (int(x, 16) for x in words[3].split(":"))
                return os.makedev(major, minor), int(words[4]), words[5].rstrip("\n")
    raise ValueError("canonical FD mapping missing from proc maps")


def present_file_mappings(pid, file_identity, mapping_path=None):
    result = {}
    with (
        open(f"/proc/{pid}/maps") as maps,
        open(f"/proc/{pid}/pagemap", "rb", buffering=0) as flags,
    ):
        for line in maps:
            words = line.split(maxsplit=5)
            major, minor = (int(x, 16) for x in words[3].split(":"))
            if (os.makedev(major, minor), int(words[4])) != file_identity:
                continue
            if mapping_path is not None and (
                len(words) != 6 or words[5].rstrip("\n") != mapping_path
            ):
                continue
            low, high = (int(x, 16) for x in words[0].split("-"))
            offset = int(words[2], 16)
            # Each proc read is bounded even for a large contiguous DAX mapping.
            for start in range(low, high, PAGE * 512):
                count = min(512, (high - start) // PAGE)
                raw = os.pread(flags.fileno(), count * 8, start // PAGE * 8)
                if len(raw) != count * 8:
                    raise ValueError("short pagemap observation")
                for index in range(count):
                    bits = int.from_bytes(raw[index * 8 : index * 8 + 8], "little")
                    if bits & PRESENT_FILE == PRESENT_FILE:
                        address = start + index * PAGE
                        result[address] = offset + address - low
    return result


def process_start(pid):
    return Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()[19]


def observe(pids, backing, payload):
    """Return exact target-page/inode/offset intersections; absent sharing is valid."""
    if not pids or len(set(pids)) != len(pids):
        raise ValueError("distinct live process identities required")
    data = Path(payload).read_bytes()
    if not data or len(data) % PAGE:
        raise ValueError("payload must contain full pages")
    expected = {}
    for index in range(len(data) // PAGE):
        page = data[index * PAGE : (index + 1) * PAGE]
        key = hashlib.sha256(page).digest()
        if key in expected:
            raise ValueError("target payload pages must have unique identities")
        expected[key] = index
    with open(backing, "rb", buffering=0) as source:
        stat = os.fstat(source.fileno())
        device, inode, mapping_path = mapping_identity(source, stat)
        file_id = device, inode
        starts = {pid: process_start(pid) for pid in pids}
        before = {pid: present_file_mappings(pid, file_id, mapping_path) for pid in pids}
        offsets = sorted({offset for row in before.values() for offset in row.values()})
        matched = {}
        for offset in offsets:
            if offset % PAGE or offset < 0 or offset >= stat.st_size:
                raise ValueError("mapping outside canonical backing")
            # ELF metadata can end in a valid partial file page. It cannot be
            # one of the controlled, aligned full payload pages; do not pad it
            # or read beyond EOF merely to construct a possible match.
            if offset + PAGE > stat.st_size:
                continue
            page = os.pread(source.fileno(), PAGE, offset)
            if len(page) != PAGE:
                raise ValueError("short canonical page read")
            index = expected.get(hashlib.sha256(page).digest())
            if index is not None and page == data[index * PAGE : (index + 1) * PAGE]:
                matched[offset] = index
        after = {pid: present_file_mappings(pid, file_id, mapping_path) for pid in pids}
        if any(process_start(pid) != starts[pid] for pid in pids):
            raise ValueError("process identity changed during evidence collection")
        rows, slots = [], []
        for pid in pids:
            observed = sorted(
                {
                    (matched[offset], offset)
                    for address, offset in before[pid].items()
                    if offset in matched and after[pid].get(address) == offset
                }
            )
            slots.append(set(observed))
            rows.append(
                dict(
                    pid=pid,
                    starttime=starts[pid],
                    payload_pages=len({index for index, _ in observed}),
                    payload_index_and_file_offset=[list(x) for x in observed],
                )
            )
        common = sorted(set.intersection(*slots))
        return dict(
            schema="pvisor-library-file-sharing/v2",
            scope="stable observed present file PTEs and full-byte canonical matches of controlled payload content in guest RAM; not guest virtual-address attribution or net savings",
            device=stat.st_dev,
            inode=stat.st_ino,
            payload_sha256=hashlib.sha256(data).hexdigest(),
            maps_device=device,
            mapping_path=mapping_path,
            target_pages=len(data) // PAGE,
            processes=rows,
            shared_pages_all_processes=len({index for index, _ in common}),
            shared_payload_index_and_file_offset=[list(x) for x in common],
        )


def pool_backing(pid):
    """Locate the one physical-pool arena, deduplicating its read/write FDs."""
    found = {}
    for fd in Path(f"/proc/{pid}/fd").iterdir():
        try:
            if "memfd:pvisor-shared-ram" in os.readlink(fd):
                found[identity(fd)] = fd
        except FileNotFoundError:
            continue
    if len(found) != 1:
        raise ValueError("one physical pool arena required")
    return next(iter(found.values()))


def file_mapping_stats(text, file_identity, mapping_path):
    """Retain kernel RSS/PSS for one exact file view; never alias overlay devices."""
    mappings = []
    selected = None
    for line in text.splitlines():
        words = line.split(maxsplit=5)
        if len(words) >= 5 and "-" in words[0] and ":" in words[3]:
            major, minor = (int(x, 16) for x in words[3].split(":"))
            selected = None
            if (
                (os.makedev(major, minor), int(words[4])) == file_identity
                and len(words) == 6
                and words[5] == mapping_path
            ):
                selected = dict(header=line)
                mappings.append(selected)
        elif (
            selected is not None
            and words
            and words[0]
            in (
                "Rss:",
                "Pss:",
                "Shared_Clean:",
                "Shared_Dirty:",
                "Private_Clean:",
                "Private_Dirty:",
            )
        ):
            selected[words[0][:-1].lower() + "_bytes"] = int(words[1].split()[0]) * 1024
    if not mappings or any("rss_bytes" not in row or "pss_bytes" not in row for row in mappings):
        raise ValueError("complete exact-file smaps accounting required")
    rss = sum(row["rss_bytes"] for row in mappings)
    pss = sum(row["pss_bytes"] for row in mappings)
    if not 0 < pss <= rss:
        raise ValueError("invalid exact-file RSS/PSS accounting")
    return dict(
        mappings=mappings,
        rss_bytes=rss,
        pss_bytes=pss,
        scope="kernel smaps for the complete library view, including ELF metadata; PSS has per-VMA KiB rounding",
    )


def validate_library(raw, cfg, root):
    """Recheck retained data-path/target evidence independently of worker success."""
    mode, hints = details(cfg)
    receipt = raw.get("library_audit", {})
    path = root / "library-evidence.json"
    if (
        receipt.get("status") != "passed"
        or not path.is_file()
        or digest(path) != receipt.get("evidence_sha256")
    ):
        raise ValueError("library target evidence missing or changed")
    evidence = json.loads(path.read_text())
    if (
        evidence.get("status") != "passed"
        or evidence.get("variant") != cfg["library_variant"]
        or evidence.get("payload_sha256") != cfg["hashes"]["1:0"]
    ):
        raise ValueError("library target identity mismatch")
    phases = {p["name"]: p for p in raw["phases"]}
    if not (
        phases["readback"]["monotonic_ns"]
        <= receipt["started_ns"]
        <= evidence["observed_start_ns"]
        <= evidence["observed_end_ns"]
        <= receipt["finished_ns"]
        <= phases["cow-25"]["monotonic_ns"]
    ):
        raise ValueError("library audit overlaps timed readback or private writes")
    phase = next(p for p in raw["phases"] if p["name"] == "idle-60")
    guests = set(phase["guest_pids"])
    settings = evidence.get("observed_hint_settings", [])
    if (
        len(settings) != 4
        or {row["pid"] for row in settings} != guests
        or any(row["file_hints"] != hints for row in settings)
    ):
        raise ValueError("VM file-hint setting evidence missing or changed")
    for index in range(1, 5):
        lines = (root / f"vm{index}.stdout").read_text(errors="replace").splitlines()
        if not any(line.startswith(f"LIBRARY_MODE {mode} statx_attributes ") for line in lines):
            raise ValueError("library guest data path missing")
    sharing = evidence.get("sharing")
    if cfg["arm"] == "docker-rootless":
        validate_docker_views(evidence.get("docker_file_views"), cfg, root, phase)
    elif evidence.get("docker_file_views") is not None:
        raise ValueError("unexpected Docker file-view evidence")
    requires_target = cfg["arm"] == "pvisor-physical" or mode == "dax"
    if requires_target != (sharing is not None):
        raise ValueError("library sharing evidence scope mismatch")
    if sharing is None:
        return evidence
    starts = {p["pid"]: p["starttime"] for p in phase["processes"]}
    rows = sharing["processes"]
    if (
        sharing.get("schema") != "pvisor-library-file-sharing/v2"
        or sharing.get("target_pages") != 16384
        or sharing.get("payload_sha256") != cfg["hashes"]["1:0"]
        or len(rows) != 4
        or {p["pid"] for p in rows} != guests
    ):
        raise ValueError("library target process/payload evidence mismatch")
    if (
        not isinstance(sharing.get("maps_device"), int)
        or sharing["maps_device"] < 0
        or not isinstance(sharing.get("inode"), int)
        or sharing["inode"] <= 0
        or not isinstance(sharing.get("mapping_path"), str)
        or not sharing["mapping_path"]
    ):
        raise ValueError("calibrated mapping identity missing")
    all_slots = []
    for row in rows:
        slots = [tuple(x) for x in row["payload_index_and_file_offset"]]
        if (
            row["starttime"] != starts[row["pid"]]
            or len(set(slots)) != len(slots)
            or any(
                not (0 <= index < 16384) or offset < 0 or offset % 4096 for index, offset in slots
            )
            or row["payload_pages"] != len({index for index, _ in slots})
        ):
            raise ValueError("invalid target file-page evidence")
        all_slots.append(set(slots))
    common = set.intersection(*all_slots)
    retained = [tuple(x) for x in sharing["shared_payload_index_and_file_offset"]]
    if (
        len(set(retained)) != len(retained)
        or set(retained) != common
        or sharing["shared_pages_all_processes"] != len({index for index, _ in common})
    ):
        raise ValueError("cross-VM same-slot intersection mismatch")
    if mode == "dax" and not common:
        raise ValueError("shared-file target sharing absent")
    return evidence


def validate_docker_views(observation, cfg, root, phase):
    """Audit each overlay view and its raw kernel PSS without inventing aliases."""
    if (
        not observation
        or observation.get("schema") != "pvisor-docker-library-views/v1"
        or observation.get("shared_target_pages_all_processes") is not None
    ):
        raise ValueError("Docker file-view evidence missing or falsely equated")
    views = observation["processes"]
    guests = set(phase["guest_pids"])
    starts = {p["pid"]: p["starttime"] for p in phase["processes"]}
    if len(views) != 4 or {view["pid"] for view in views} != guests:
        raise ValueError("Docker file-view process ownership mismatch")
    library = Path(cfg["inputs"]) / "libraries/libpayload.so"
    canonical, source_bytes = digest(library), library.stat().st_size
    for view in views:
        pid, proof = view["pid"], view["target"]
        processes = proof.get("processes", [])
        if (
            view["source_sha256"] != canonical
            or proof.get("schema") != "pvisor-library-file-sharing/v2"
            or proof.get("target_pages") != 16384
            or proof.get("payload_sha256") != cfg["hashes"]["1:0"]
            or len(processes) != 1
            or processes[0]["pid"] != pid
            or processes[0]["starttime"] != starts[pid]
            or proof.get("mapping_path") != "/libraries/libpayload.so"
            or not isinstance(proof.get("maps_device"), int)
            or proof["maps_device"] < 0
            or not isinstance(proof.get("inode"), int)
            or proof["inode"] <= 0
        ):
            raise ValueError("Docker per-view canonical identity mismatch")
        slots = [tuple(x) for x in processes[0]["payload_index_and_file_offset"]]
        if (
            len(slots) != 16384
            or len(set(slots)) != 16384
            or len({offset for _, offset in slots}) != 16384
            or {index for index, _ in slots} != set(range(16384))
            or processes[0]["payload_pages"] != 16384
            or proof["shared_pages_all_processes"] != 16384
            or [tuple(x) for x in proof["shared_payload_index_and_file_offset"]] != slots
            or any(
                offset < 0 or offset % 4096 or offset + 4096 > source_bytes for _, offset in slots
            )
        ):
            raise ValueError("Docker target payload PTE evidence incomplete")
        expected = {f"docker-library-{pid}-{boundary}.smaps" for boundary in ("before", "after")}
        if set(view["smaps_sha256"]) != expected:
            raise ValueError("Docker exact-file raw accounting missing")
        for boundary in ("before", "after"):
            path = root / f"docker-library-{pid}-{boundary}.smaps"
            if digest(path) != view["smaps_sha256"][path.name]:
                raise ValueError("Docker exact-file raw accounting changed")
            stats = file_mapping_stats(
                path.read_text(), (proof["maps_device"], proof["inode"]), proof["mapping_path"]
            )
            if stats != view["accounting_" + boundary] or stats["rss_bytes"] < 64 * 1024**2:
                raise ValueError("Docker exact-file accounting mismatch")
