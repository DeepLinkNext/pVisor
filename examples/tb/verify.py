#!/usr/bin/env python3
"""Compare saved three-backend evidence without executing guest code."""

import argparse
import ast
import csv
import hashlib
import io
import json
import math
import re
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

import tomllib

ARMS = ("docker", "linux-fw", "rngk")
LISTING = re.compile(
    r"^([dlcbps-][rwxStTs-]{9})\s+(\d+)\s+(\S+)\s+(\S+)\s+(\S+)\s+"
    r"[A-Z][a-z]{2}\s+\d{1,2}\s+(?:\d\d:\d\d|\d{4})\s+(.+)$"
)
LOG_PREFIX = re.compile(
    r"^\[?\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(?:[.,]\d+)?(?:Z|[+-]\d\d:?\d\d)?\]?"
    r"(?=\s+\[?(?:INFO|DEBUG|WARN(?:ING)?|ERROR|CRITICAL)\b)"
)


def terminal(text):
    """Normalize presentation noise, not dates in task answers or error codes."""
    lines = []
    for line in text.splitlines():
        line = re.sub(r"\x1b\[[0-9;]*m", "", line).rstrip()
        listing = LISTING.fullmatch(line)
        if listing:
            mode, links, owner, group, size, name = listing.groups()
            if name in (".", "..") and mode.startswith("d"):
                continue
            line = " ".join((mode, links, owner, group, size, name))
        line = LOG_PREFIX.sub("<time>", line)
        line = re.sub(
            r"(?i)\b(elapsed|duration|took|finished in)([:= ]+)\d+(?:\.\d+)?\s*"
            r"(?:ms|s|seconds?)\b",
            r"\1\2<time>",
            line,
        )
        line = re.sub(
            r"(\d+ (?:passed|failed|errors?|skipped)) in [\d.]+s\b", r"\1 in <time>", line
        )
        line = re.sub(r" object at 0x[0-9a-fA-F]+>", " object at <address>>", line)
        lines.append(line)
    return "\n".join(lines)


def json_object(pairs):
    if len(dict(pairs)) != len(pairs):
        raise ValueError("duplicate JSON keys")
    return dict(pairs)


def content(name, raw):
    """Return a comparable value, validating known task-specific contracts."""
    if not raw:
        raise ValueError("empty file")
    suffix = Path(name).suffix
    if suffix not in {
        ".py",
        ".json",
        ".csv",
        ".ics",
        ".toml",
        ".xml",
        ".txt",
        ".md",
        ".cpp",
        ".c",
        ".R",
        ".html",
        ".sql",
        ".sparql",
        ".v",
        ".vim",
        ".red",
    }:
        return raw
    text = raw.decode("utf-8-sig").replace("\r\n", "\n")
    if not text.strip():
        raise ValueError("blank file")
    if suffix == ".py":
        ast.parse(text)
    elif suffix == ".json":
        obj = json.loads(text, object_pairs_hook=json_object)
        if name == "/app/recover.json" and (not isinstance(obj, list) or not obj):
            raise ValueError("no recovered rows")
        if name == "/app/recovered.json" and (not isinstance(obj, list) or len(obj) != 11):
            raise ValueError("expected 11 recovered rows")
        return json.dumps(obj, sort_keys=True, allow_nan=False)
    elif suffix == ".toml":
        return tomllib.loads(text)
    elif suffix == ".xml":
        if "<!DOCTYPE" in text:
            raise ValueError("unexpected XML doctype")
        return ET.canonicalize(text, strip_text=True)
    elif suffix == ".ics":
        return re.sub(r"(?m)^(DTSTAMP|CREATED|LAST-MODIFIED):\d{8}T\d{6}Z$", r"\1:<time>", text)
    elif suffix == ".csv":
        rows = list(csv.reader(io.StringIO(text), strict=True))
        if len(rows) < 2 or any(len(row) != len(rows[0]) for row in rows):
            raise ValueError("missing data or inconsistent CSV columns")
        if name in ("/app/learned_dag.csv", "/app/intervened_dag.csv"):
            edges = rows[1:]
            expected = 6 if name == "/app/learned_dag.csv" else 5
            if (
                rows[0] != ["to", "from"]
                or len(set(map(tuple, edges))) != len(edges)
                or len(edges) != expected
            ):
                raise ValueError("invalid DAG header or edge count")
            return sorted(edges)
        if name == "/app/final_bn_sample.csv":
            if rows[0] != ["U", "Y", "R", "D", "M"] or len(rows) != 10001:
                raise ValueError("invalid sample shape or column order")
            values = [tuple(map(float, row)) for row in rows[1:]]
            if any(row[1] != 0 or not all(map(math.isfinite, row)) for row in values):
                raise ValueError("invalid intervention or non-finite sample")
            return values
        return rows
    elif name == "/tmp/browser-ok.txt" and text.strip() != "ok":
        raise ValueError("browser probe did not report success")
    elif name == "/app/answer.txt" and not re.fullmatch(r"[0-9]+\n?", text):
        raise ValueError("expected an integer")
    elif name == "/app/training_output.txt":
        return terminal(text)
    return text


def evidence(directory, result, solution):
    if solution:
        log = (directory / "run.log").read_bytes().decode()
        cases = re.findall(r"(?m)^.*?test_outputs\.py::(\S+) (PASSED|FAILED|ERROR|SKIPPED)\b", log)
        counts = re.findall(r"(?m)^=+ (\d+) passed in [\d.]+s =+$", log)
        if (
            not cases
            or counts != [str(len(cases))]
            or any(status != "PASSED" for _, status in cases)
        ):
            raise ValueError("missing or failed pytest results")
        # Installation logs vary by wheel build and cache. Keep test output and diagnostics.
        start = re.search(r"(?m)^=+ test session starts =+$", log)
        if not start:
            raise ValueError("missing pytest session")
        diagnostics = re.findall(
            r"(?im)^.*(?:error:|traceback|exception:).*$", log[: start.start()]
        )
        return log, terminal(log[start.start() :]), (diagnostics, cases)
    data = json.loads((directory / "replay.json").read_bytes())
    calls = data["calls"]
    if not calls or len(calls) != result["calls"] or data.get("reward") != result.get("reward"):
        raise ValueError("inconsistent replay record")
    frame = calls[-1]["terminal"]
    if not frame or hashlib.sha256(frame.encode()).hexdigest() != result["frame"]:
        raise ValueError("missing or changed terminal frame")
    checkpoints = [
        (
            c["tool_call_id"],
            c["function_name"],
            c.get("outcome"),
            c.get("shell_status"),
            c.get("dispatch_only"),
            c.get("pane_dead"),
        )
        for c in calls
    ]
    return frame, terminal(frame), checkpoints


def verify(folder, config, strict=False):
    summary = json.loads((folder / "summary.json").read_bytes())
    mode = summary.get("mode", "default")
    solution = mode == "solution"
    outputs = config["outputs"] + (config.get("solution_outputs", []) if solution else [])
    if summary["number"] != config["number"] or not outputs:
        raise ValueError("wrong task or output list; rerun with current configuration")
    runs = {r["backend"]: r for r in summary["runs"]}
    if summary.get("error") or len(summary["runs"]) != 3 or set(runs) != set(ARMS):
        raise ValueError("need one complete three-backend attempt")
    report = {
        "record": str(folder),
        "trial": summary["trial"],
        "mode": mode,
        "official": "not evaluated",
        "checks": {},
        "warnings": [],
        "errors": [],
    }
    errors = report["errors"]
    if summary["outputs"] != outputs:
        errors.append("output list changed since recording; rerun with current configuration")
    items = {}
    expected = 0 if solution else summary["expected"]
    if solution:
        if summary["inputs"].get("test_outputs.py") != config["solution_verifier_sha256"]:
            raise ValueError("unexpected solution verifier")
        verifier = (
            Path(__file__).resolve().parent / str(config["number"]) / "trajectories/verifier.py.txt"
        )
        source = verifier.read_bytes()
        if hashlib.sha256(source).hexdigest() != config["solution_verifier_sha256"]:
            raise ValueError("changed local verifier")
        tests = sorted(
            n.name
            for n in ast.parse(source).body
            if isinstance(n, ast.FunctionDef) and n.name.startswith("test_")
        )
    for arm in ARMS:
        r = runs[arm]
        directory = folder / arm
        if not r["complete"] or r.get("error") or r["exit"] != 0 or r["calls"] != expected:
            errors.append(f"{arm}: incomplete or failed execution")
            continue
        try:
            text, normalized, states = evidence(directory, r, solution)
            if solution and sorted(name for name, _ in states[1]) != tests:
                raise ValueError("pytest cases do not match the task verifier")
            if not solution:
                if re.search(
                    r"(?m)^(?:Traceback \(most recent call last\):|\w*Error:|ERROR:)", text
                ):
                    report["warnings"].append(f"{arm}: error visible in final frame")
                if any(state[4] for state in states):
                    report["warnings"].append(f"{arm}: inputs without shell confirmation")
            items.setdefault("terminal", {})[arm] = (text, normalized)
            items.setdefault("checkpoints", {})[arm] = (states, states)
        except (OSError, ValueError, KeyError) as exc:
            errors.append(f"{arm}: terminal: {exc}")
        for name in outputs:
            digest = r["files"].get(name)
            if name not in summary["outputs"] or not digest or name in r["copy_errors"]:
                errors.append(f"{arm}: {name}: missing or not collected")
                continue
            path = directory / f"artifact-{summary['outputs'].index(name)}"
            try:
                if path.is_symlink() or not path.is_file():
                    raise ValueError("no retained regular file")
                raw = path.read_bytes()
                if hashlib.sha256(raw).hexdigest() != digest:
                    raise ValueError("artifact digest mismatch")
                items.setdefault(name, {})[arm] = (digest, content(name, raw))
            except (
                OSError,
                ValueError,
                SyntaxError,
                ET.ParseError,
                csv.Error,
                RecursionError,
            ) as exc:
                errors.append(f"{arm}: {name}: {exc}")
    for key in ["terminal", "checkpoints", *outputs]:
        values = items.get(key, {})
        checks = report["checks"][key] = {}
        for arm in ARMS[1:]:
            if "docker" not in values or arm not in values:
                checks[arm] = "unverified"
            elif values["docker"][0] == values[arm][0]:
                checks[arm] = "exact"
            elif not strict and values["docker"][1] == values[arm][1]:
                checks[arm] = "equivalent"
            else:
                checks[arm] = "different"
                errors.append(f"{arm}: {key} differs from docker")
    if solution or "test_outputs.py" in summary["inputs"]:
        passed = len(items.get("terminal", {})) == 3 and (
            solution or all(r.get("reward") == 1 for r in runs.values())
        )
        report["official"] = "passed" if passed else "not confirmed"
        if not passed:
            errors.append("official verification not confirmed")
    report["consistent"] = not errors
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--strict", action="store_true", help="require exact bytes and terminal output"
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--replay", action="store_true", help="select default replay even for solved tasks"
    )
    mode.add_argument("--record", type=Path, help="explicit run, solution, sync or batch directory")
    args = parser.parse_args()
    link = Path(sys.argv[0]).absolute().parent / "task.json"
    try:
        config = json.loads(link.read_text())
        task = link.resolve().parent
        work = task / ".work"
        if args.record:
            folder = args.record.resolve()
            if not folder.is_relative_to(work.resolve()):
                raise ValueError("record must be under this task's .work directory")
        else:
            solution = not args.replay and (task / "solution.sh").exists()
            paths = work.glob(("solution-" if solution else "run-") + "*/summary.json")
            folder = None
            for path in sorted(paths, key=lambda p: p.stat().st_mtime, reverse=True):
                data = json.loads(path.read_bytes())
                if (not solution and data.get("selection", "all") == "all") or (
                    solution and len(data.get("backends", ARMS)) == 3
                ):
                    folder = path.parent
                    break
            if folder is None:
                raise ValueError("no three-backend record; run test.sh or reproduce.sh first")
        if folder.name.startswith("batch-"):
            trials = json.loads((link.parent / "trajectories/manifest.json").read_text())
            folders = [folder / trial for trial in trials]
        else:
            folders = [folder]
        reports = [verify(path, config, args.strict) for path in folders]
    except (OSError, ValueError, KeyError, TypeError) as exc:
        parser.error(str(exc))
    print(json.dumps(reports, indent=2, ensure_ascii=False))
    return 0 if all(r["consistent"] for r in reports) else 1


if __name__ == "__main__":
    sys.exit(main())
