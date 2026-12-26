"""Load a small public fixture or a digest-locked, locally supplied trace."""

import hashlib
import json
from pathlib import Path

HERE = Path(__file__).resolve().parent
LOCK = json.loads((HERE / "corpus.json").read_bytes())


def sha(data):
    return hashlib.sha256(data).hexdigest()


def encode(value):
    return json.dumps(value, ensure_ascii=False, separators=(",", ":")).encode()


def checked(path, digest):
    raw = path.read_bytes()
    if sha(raw) != digest:
        raise ValueError(f"checksum mismatch: {path.name}")
    return raw


def validate(steps, count, commands_sha256):
    if len(steps) != count:
        raise ValueError("step count changed")
    for i, item in enumerate(steps, 1):
        cmd = item["command"]
        if not cmd or "\0" in cmd or item["step"] != i or sha(cmd.encode()) != item["sha256"]:
            raise ValueError(f"invalid command at step {i}")
    if sha(encode([s["command"] for s in steps])) != commands_sha256:
        raise ValueError("command sequence changed")


def smoke():
    meta = LOCK["smoke"]
    steps = json.loads(checked(HERE / "smoke.json", meta["file_sha256"]))
    validate(steps, meta["steps"], meta["commands_sha256"])
    return meta, steps


def manifest(pack):
    return json.loads(checked(pack / "manifest.json", LOCK["manifest_sha256"]))


def load(pack, catalog, group, slot):
    ids = catalog["groups"][group]
    if not 1 <= slot <= len(ids):
        raise ValueError("slot outside the selected group")
    meta = catalog["traces"][ids[slot - 1]]
    raw = checked(pack / meta["file"], meta["file_sha256"])
    steps = [json.loads(line) for line in raw.splitlines()]
    validate(steps, meta["steps"], meta["commands_sha256"])
    return meta, steps


def verify(pack):
    catalog = manifest(pack)
    for group, expected in LOCK["groups"].items():
        ids = catalog["groups"][group]
        counts = [len(load(pack, catalog, group, i)[1]) for i in range(1, len(ids) + 1)]
        if [len(ids), sum(counts), counts.count(0)] != expected:
            raise ValueError(f"cohort drift: {group}")
        print(group, len(ids), "traces,", sum(counts), "commands,", counts.count(0), "empty")


def environment(meta, inputs):
    """Resolve original image environment and task overrides without publishing them."""
    tasks = json.loads((inputs / "tasks.json").read_bytes())
    task = next(t for t in tasks if t["task_id"] == meta["task"])
    path = (inputs / task["source_path"]).resolve()
    path.relative_to(inputs.resolve())
    source = json.loads(checked(path, meta["env_source_sha256"]))
    digest = meta["config"].split(":")[1]
    config = json.loads(checked(inputs / "oci" / "blobs" / "sha256" / digest, digest))
    env = dict(kv.split("=", 1) for kv in config["config"]["Env"])
    env.update(source["info"]["config"]["environment"].get("env", {}))
    if meta["env_sha256"] and sha(encode(dict(sorted(env.items())))) != meta["env_sha256"]:
        raise ValueError("environment mismatch")
    return env
