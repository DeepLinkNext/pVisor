"""Recompute the Image Pack tables from complete, disjoint fixed-round batches."""

import argparse
import hashlib
import json
import random
import statistics
from pathlib import Path

ARMS = ("docker", "linux-oci", "linux-pack", "rngk-oci", "rngk-pack")


def checksum(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def paired_difference(rows, arm, baseline):
    """Median of within-round differences and a paired percentile interval in ms."""
    diffs = [
        (row[arm]["cold"]["ready_ns"] - row[baseline]["cold"]["ready_ns"]) / 1e6 for row in rows
    ]
    rng = random.Random(821)
    estimates = sorted(statistics.median(rng.choices(diffs, k=len(diffs))) for _ in range(5000))
    return [round(x, 2) for x in (statistics.median(diffs), estimates[125], estimates[4874])]


def summarize(batch):
    manifest = json.loads((batch / "manifest.json").read_text())
    rounds = json.loads((batch / "rounds.json").read_text())
    requests = {arm: [] for arm in ARMS}
    guest_index = manifest["image"].get("guest_index_v1")
    if (
        manifest["benchmark_id"] != "B-LAZY-STARTUP"
        or manifest["warmup"] != 3
        or manifest["rounds"] != 30
        or len(rounds) != 30
    ):
        raise ValueError("expected three warmups and 30 complete rounds")
    for i in range(33):
        folder = batch / f"{i:02}"
        if sorted(json.loads((folder / "order.json").read_text())) != list(ARMS):
            raise ValueError(f"invalid order in {folder}")
        for arm in ARMS:
            sample = json.loads((folder / arm / "sample.json").read_text())
            if i >= 3 and rounds[i - 3][arm] != sample:
                raise ValueError(f"sample mismatch in {folder / arm}")
            pull = json.loads((folder / arm / "pull/exit.json").read_text())
            if not pull["valid"] or sample["cold"]["pull_ns"] != pull["elapsed_ns"]:
                raise ValueError(f"invalid image pull in {folder / arm}")
            for state in ("cold", "warm"):
                path = folder / arm / state
                obs = sample[state]
                trace = [
                    json.loads(line) for line in (path / "responses.jsonl").read_text().splitlines()
                ]
                timing = json.loads((path / "timing.json").read_text())
                index_reads = [
                    (item["path"], item["offset"], item["bytes"])
                    for item in trace
                    if item["path"].endswith("/guest-index-v1.zst")
                ]
                expected = []
                if guest_index and arm == "rngk-pack" and state == "cold":
                    revision = manifest["source"].split("/")[-1]
                    expected = [(f"/{revision}/guest-index-v1.zst", 0, guest_index["bytes"])]
                if index_reads != expected:
                    raise ValueError(f"unexpected guest index transfer in {path}")
                if state == "cold" and i >= 3:
                    requests[arm].append(len(trace))
                if (
                    timing["exit_code"] != 0
                    or (path / "stdout").read_bytes() != b"PACK_READY\n"
                    or (state == "warm" and obs["pull_ns"] != 0)
                    or obs["ready_ns"] != timing["ready_ns"] + obs["pull_ns"]
                    or obs["exit_ns"] != timing["exit_ns"] + obs["pull_ns"]
                    or obs["bytes"] != sum(item["bytes"] for item in trace)
                    or obs["content_bytes"]
                    != sum(item["bytes"] for item in trace if "/blobs/" in item["path"])
                    or (obs["content_bytes"] > 0) != (state == "cold")
                ):
                    raise ValueError(f"invalid measurement in {path}")
    result = {
        "batch": batch.name,
        "case": manifest["case"],
        "oci": manifest["image"]["digest"],
        "revision": manifest["source"].split("/")[-1],
        "manifest_sha256": checksum(batch / "manifest.json"),
        "rounds_sha256": checksum(batch / "rounds.json"),
        "medians": {},
        "pack_minus_oci_ms": {},
        "pack_minus_docker_ms": {},
    }
    if guest_index:
        result["guest_index_v1"] = guest_index
    for arm in ARMS:
        values = {"cold_get_responses": statistics.median(requests[arm])}
        for state in ("cold", "warm"):
            for field, scale, unit in [("ready_ns", 1e6, "ms"), ("bytes", 2**20, "MiB")]:
                value = statistics.median(row[arm][state][field] for row in rounds)
                values[f"{state}_{unit}"] = round(value / scale, 2)
        result["medians"][arm] = values
    for kernel in ("linux", "rngk"):
        result["pack_minus_oci_ms"][kernel] = paired_difference(
            rounds, kernel + "-pack", kernel + "-oci"
        )
        result["pack_minus_docker_ms"][kernel] = paired_difference(
            rounds, kernel + "-pack", "docker"
        )
    return result


def report(paths):
    batches = [summarize(path) for path in paths]
    manifests = [json.loads((path / "manifest.json").read_text()) for path in paths]
    identities = {}
    for field in ("pvisor", "docker", "engine", "observer", "host_kernel"):
        if len({m[field] for m in manifests}) != 1:
            raise ValueError(f"mixed {field} across experiments")
        identities[field] = manifests[0][field].strip()
    return {
        "benchmark_id": "B-LAZY-STARTUP",
        "scope": "image-pack-v1-https-loopback",
        "role": "user-facing",
        "instance": {"cpus": 2, "memory_mib": 512, "network": "none"},
        "timing": "cold: image pull + run to checked output; warm: new run only",
        "transfer": "HTTPS response bodies through normal exit including metadata",
        "interval": "median paired differences, bootstrap 95%, 5000 resamples, seed 821",
        "rounds_per_case": 30,
        "artifacts": identities,
        "batches": batches,
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("batches", type=Path, nargs="+")
    print(json.dumps(report(parser.parse_args().batches), indent=2))
