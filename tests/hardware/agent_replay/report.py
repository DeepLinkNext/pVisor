"""Offline comparison of command receipts, test summaries and final Git changes."""

import json
import re

from .dataset import checked
from .runner import ARMS


def summaries(command, data):
    """Only compare recognizable outcomes. Ignore durations and package order."""
    if not re.search(r"\b(test|tests|pytest|unittest|jest|vitest)\b", command):
        return []
    text = re.sub(r"\x1b\[[0-9;]*m", "", data.decode(errors="replace"))
    found = []
    for line in text.splitlines():
        line = line.strip()
        if len(line) > 3000:
            continue
        if re.search(r"\bgo\s+test\b", command):
            match = re.match(r"(ok|FAIL)\s+([^\s:-]\S*)", line)
            if match:
                found.append("go " + " ".join(match.groups()))
        if line.startswith("test result: "):
            found.append(line.split("finished in")[0].strip())
        elif re.match(
            r"^(?:=+\s+)?\d+ (passed|failed|skipped|errors?|warnings?)\b|^(?:Tests|Test Suites|Test Files):",
            line,
        ):
            counts = re.findall(
                r"\b\d+ (?:passed|failed|skipped|errors?|xfailed|xpassed|deselected)\b", line
            )
            if counts:
                found.append(" ".join(sorted(counts)))
        elif re.fullmatch(r"# (pass|fail|skipped|todo|tests) \d+", line):
            found.append(line)
    for count, result in re.findall(
        r"(?m)^Ran (\d+) tests? in [\d.]+s\s+(OK[^\n]*|FAILED[^\n]*)", text
    ):
        found.append("unittest " + count + " " + result)
    return sorted(found)


def read_row(dest, arm, meta, steps):
    row = json.loads((dest / arm / "row.json").read_bytes())
    expected = dict(
        backend=arm,
        trace=meta["id"],
        commands=meta["commands_sha256"],
        complete=True,
        removed=True,
        expected=len(steps),
        timeout_s=180,
    )
    if any(row.get(k) != v for k, v in expected.items()) or len(row["steps"]) != len(steps):
        raise ValueError(f"{arm}: incomplete or incompatible replay")
    initial = row["initial"]
    if initial["wal"] != (arm == "rngk") or not initial["head"].startswith(meta.get("base", "")):
        raise ValueError(f"{arm}: unexpected initial state")
    if "manifest" in meta and not row["image"].endswith("@" + meta["manifest"]):
        raise ValueError(f"{arm}: unexpected image")
    if not re.fullmatch("[a-f0-9]{64}", row["final"]["patch"]):
        raise ValueError(f"{arm}: missing patch digest")
    return row


def compare(dest, meta, steps):
    if not steps:
        raise ValueError("empty trace")
    rows = [read_row(dest, arm, meta, steps) for arm in ARMS]
    baselines = {(r["image"], *(r["initial"][k] for k in ("head", "tree", "env"))) for r in rows}
    if len(baselines) != 1:
        raise ValueError("image, checkout or environment differs")
    patch_same = all(r["final"] == rows[0]["final"] for r in rows)
    differences = {"status": [], "output": [], "tests": []}
    tests_seen = 0
    for i, step in enumerate(steps, 1):
        values = {}
        for row in rows:
            arm = row["backend"]
            item = row["steps"][i - 1]
            if item["command"] != step["sha256"]:
                raise ValueError(f"{arm} step {i}: command mismatch")
            streams = []
            for key in ("stdout", "stderr"):
                data = checked(dest / arm / f"{i:03}.{key}", item[key]["sha256"])
                if len(data) != item[key]["size"]:
                    raise ValueError(f"{arm} step {i}: invalid {key} size")
                streams.append(data)
            values[arm] = dict(
                status=(item["rc"], item["timeout"]),
                output=(item["stdout"]["sha256"], item["stderr"]["sha256"]),
                tests=summaries(step["command"], b"\n".join(streams)),
            )
        tests_seen += any(v["tests"] for v in values.values())
        for key, mismatches in differences.items():
            if any(v[key] != values["docker"][key] for v in values.values()):
                mismatches.append({"step": i, "values": {k: v[key] for k, v in values.items()}})
    counts = {
        r["backend"]: dict(
            nonzero=sum(s["rc"] != 0 for s in r["steps"]),
            timeouts=sum(s["timeout"] for s in r["steps"]),
            patch=r["final"]["patch"],
        )
        for r in rows
    }
    same = patch_same and not differences["tests"] and not differences["status"]
    if "manifest" not in meta:
        same = (
            same
            and not differences["output"]
            and rows[0]["final"]["size"] > 0
            and not any(c["timeouts"] or c["nonzero"] for c in counts.values())
        )
    if "manifest" in meta:
        for row in rows:
            arm = row["backend"]
            drift = [
                step["step"]
                for step, item in zip(steps, row["steps"])
                if (step["rc"], step["timeout"]) != (item["rc"], item["timeout"])
            ]
            counts[arm]["recording_status_differences"] = drift
            print(
                arm,
                len(drift),
                "status differences from recording, first step",
                drift[0] if drift else "-",
            )
    result = dict(
        trace=meta["id"],
        steps=len(steps),
        aligned=same,
        tests_seen=tests_seen,
        patch_same=patch_same,
        backends=counts,
        differences=differences,
    )
    (dest / "comparison.json").write_text(json.dumps(result, indent=2) + "\n")
    print("aligned", same, "patch_same", patch_same, "recognized test steps", tests_seen)
    for key, mismatches in differences.items():
        print(
            key,
            len(mismatches),
            "differences, first step",
            mismatches[0]["step"] if mismatches else "-",
        )
    return result
