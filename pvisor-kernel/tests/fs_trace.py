"""Capture or decode a single RNGK rootfs trace; no clock epoch shared across VM boundary."""

import argparse
from collections import Counter, defaultdict
import json
import os
from pathlib import Path
import shutil
import statistics
import struct
import subprocess
import tempfile

OPCODES = {1: "LOOKUP", 2: "FORGET", 3: "GETATTR", 14: "OPEN", 15: "READ", 16: "WRITE",
           17: "STATFS", 18: "RELEASE", 26: "INIT", 27: "OPENDIR", 35: "CREATE",
           39: "IOCTL", 0x50560006: "UNLINK_NLINK"}


def decode(guest, host):
    prefix = "rngk-fs-trace "
    records = [json.loads(line[len(prefix):]) for line in host.read_text().splitlines()
               if line.startswith(prefix)]
    if len(records) != 1:
        raise ValueError(f"expected one rootfs trace in {host}, got {len(records)}")
    record = records[0]
    service = {row[0]: row for row in record["requests"]}
    if len(service) != len(record["requests"]):
        raise ValueError("duplicate host request ID")
    dropped = {}
    active = {}
    calls = []
    scheduling = []
    requests = {}
    events = struct.iter_unpack("<4Q", guest.read_bytes())
    for ns, unique, tid, tag in sorted(events, key=lambda event: event[0]):
        cpu, kind, detail = tag >> 48, (tag >> 32) & 65535, tag & 0xffffffff
        if kind == 0:
            dropped[cpu] = unique
        elif kind == 1:
            active[tid] = len(calls)
            calls.append(dict(tid=tid, nr=detail, start_ns=ns, cpu=cpu))
        elif kind == 2:
            index = active.pop(tid, None)
            if index is not None:
                calls[index]["end_ns"] = ns
        elif kind == 3:
            if unique in requests:
                raise ValueError("duplicate guest request ID")
            req = dict(op=detail, submit_ns=ns, cpu=cpu, tid=tid, syscall=active.get(tid))
            requests[unique] = req
            if unique in service:
                _, op, queue, inline, start, duration = service[unique]
                if op != detail:
                    raise ValueError(f"opcode mismatch for request {unique}")
                req.update(queue=queue, inline=inline, host_start_ns=start, service_ns=duration)
        elif kind in (4, 5, 6) and unique in requests:
            req = requests[unique]
            field = {4: "complete", 5: "resume", 6: "irq"}[kind]
            req[field + "_ns"] = ns
            req[field + "_cpu"] = cpu
        elif kind in (7, 8, 9):
            event = dict(ns=ns, cpu=cpu, tid=tid, kind={7: "out", 8: "in", 9: "wake"}[kind])
            if kind == 9:
                event["target"] = detail
            scheduling.append(event)
    if not dropped:
        raise ValueError("missing guest CPU trailers")
    return dict(guest_dropped=dropped, host_dropped=record["dropped"],
                syscalls=calls, requests=requests, scheduling=scheduling)


def summarize(trace):
    def median(samples):
        return statistics.median(samples) if samples else "-"

    print("Dropped: guest", trace["guest_dropped"], "host", trace["host_dropped"])
    groups = defaultdict(list)
    for request in trace["requests"].values():
        groups[request["op"]].append(request)
    print("opcode requests matched inline irq median_submit_complete_ns median_service_ns median_resume_gap_ns")
    for op, rows in sorted(groups.items()):
        matched = [r for r in rows if "service_ns" in r and "complete_ns" in r]
        gaps = [r["resume_ns"] - r["complete_ns"] for r in matched if "resume_ns" in r]
        print(OPCODES.get(op, op), len(rows), len(matched), sum(r["inline"] for r in matched),
              sum("irq_ns" in r for r in matched),
              median([r["complete_ns"] - r["submit_ns"] for r in matched]),
              median([r["service_ns"] for r in matched]), median(gaps))


def check(binary, probe, output, cpus):
    output.mkdir(parents=True, exist_ok=False)
    host, guest = output / "host.log", output / "guest.bin"
    with tempfile.TemporaryDirectory(dir=output) as tmp:
        root = Path(tmp)
        root.chmod(0o755)
        (root / "etc").mkdir()
        (root / "etc/hosts").write_text("127.0.0.1 localhost\n::1 localhost\n")
        work = root / "work"
        work.mkdir(mode=0o755)
        (work / "existing").write_bytes(b"old")
        (work / "dangling").symlink_to("missing")
        (work / "first").write_bytes(b"abc")
        (work / "second").hardlink_to(work / "first")
        shutil.copy2(probe, root / "probe")
        env = dict(os.environ, PVISOR_GUEST_KERNEL="rust-native", PVISOR_RNGK_FS_TRACE="0")
        cmd = [binary, "--rootfs", root, "--cpus", str(cpus), "--memory", "256",
               "--task-stdio", "--", "/probe"]
        off = subprocess.run(cmd + ["off"], env=env, input=b"", capture_output=True,
                             check=True, timeout=30)
        assert b"rngk-fs-trace " not in off.stderr
        env["PVISOR_RNGK_FS_TRACE"] = "1"
        with guest.open("wb") as out, host.open("wb") as err:
            subprocess.run(cmd, env=env, input=b"", stdout=out, stderr=err, check=True, timeout=30)
        assert (work / "existing").read_bytes() == b"old"
        assert sorted(p.name for p in work.iterdir()) == ["dangling", "existing"]
    trace = decode(guest, host)
    assert len(trace["guest_dropped"]) == cpus
    assert not any(trace["guest_dropped"].values()) and not trace["host_dropped"]
    by_call = defaultdict(Counter)
    for req in trace["requests"].values():
        if req["syscall"] is not None:
            by_call[req["syscall"]][req["op"]] += 1
        if req["op"] in (35, 0x50560006):
            assert req["submit_ns"] <= req["complete_ns"] <= req["resume_ns"]
            assert "service_ns" in req
    # Each /work/newN walk needs the parent, but not a negative leaf LOOKUP.
    assert sum(ops[35] == 1 and ops[1] == 1 for ops in by_call.values()) >= 32
    assert sum(ops[0x50560006] == 1 and not ops[3] for ops in by_call.values()) == 34
    return trace


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--probe", type=Path)
    parser.add_argument("--cpus", type=int, default=4)
    parser.add_argument("directory", type=Path)
    args = parser.parse_args()
    directory = args.directory.resolve()
    if args.binary and args.probe:
        result = check(args.binary.resolve(), args.probe.resolve(), directory, args.cpus)
    elif not args.binary and not args.probe:
        result = decode(directory / "guest.bin", directory / "host.log")
    else:
        parser.error("pass both --binary and --probe to run the KVM check")
    (directory / "joined.json").write_text(json.dumps(result, indent=2))
    summarize(result)
