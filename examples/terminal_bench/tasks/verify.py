#!/usr/bin/env python3
"""Compare saved three-backend evidence without executing guest code."""

import argparse
import ast
import csv
import hashlib
import io
import itertools
import json
import math
import os
import re
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

import tomllib

ARMS = ("docker", "linux-fw", "rngk")
PYTEST_SUMMARY = re.compile(
    r"^=+ (\d+) passed(?:, (\d+) warnings?)? in \d+(?:\.\d+)?s(?: \(\d+:[0-5]\d:[0-5]\d\))? =+$",
    re.MULTILINE,
)
CRASH = re.compile(
    r"(?m)^(?:\*\*\* stack smashing detected \*\*\*: terminated|"
    r"(?:Segmentation fault|Aborted)(?: \(core dumped\))?|Fatal Python error: .+)$"
)
SYNTAX = re.compile(r"(?m)^(?:SyntaxError|IndentationError|TabError): [^\n]+$")
COMPILER = re.compile(
    r"(?m)^(?:error: aborting due to \d* ?previous errors?|"
    r"[^>\s:]+:\d+(?::\d+)?: (?:fatal )?error: [^\n]+)$"
)
SHELL_END = re.compile(r"(?:^|\n)pvisor-(?:outer|replay)(?:\[\d+:\d+(?::\d+)?\])?>\s*\Z")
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
        summary = PYTEST_SUMMARY.fullmatch(line)
        if summary:
            passed, warnings = summary.groups()
            suffix = f", {warnings} warnings" if warnings else ""
            lines.append(f"{passed} passed{suffix} in <time>")
            continue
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
            r"(\d+ (?:passed|failed|errors?|skipped|warnings?)) in [\d.]+s\b", r"\1 in <time>", line
        )
        line = re.sub(r" object at 0x[0-9a-fA-F]+>", " object at <address>>", line)
        lines.append(line)
    return re.sub(
        r"(?m)^(-{70}\nRan \d+ tests? in )\d+\.\d+s(?=\n\n(?:OK|FAILED)\b)",
        r"\1<time>",
        "\n".join(lines),
    )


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
        if name in (
            "/app/alpha_est.csv",
            "/app/sigma_est.csv",
            "/app/rho_est.csv",
            "/app/beta_est.csv",
        ):
            expected = 1 if name in ("/app/alpha_est.csv", "/app/sigma_est.csv") else 3
            if len(rows) != expected or any(
                len(row) != 1 or not math.isfinite(float(row[0])) for row in rows
            ):
                raise ValueError("invalid posterior estimate")
            return rows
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
    elif name == "/app/sol.sql":
        # Recognize the unsupported window form without running guest SQL on the host.
        if re.search(
            r"\b(?:COUNT|SUM|AVG|MIN|MAX)\s*\(\s*DISTINCT\s+[\w.]+\s*\)\s*OVER\b", text, re.I
        ):
            raise ValueError("SQLite does not support DISTINCT in window functions")
    elif name == "/app/answer.txt" and not re.fullmatch(r"[0-9]+\n?", text):
        raise ValueError("expected an integer")
    elif name == "/app/caffe/training_output.txt":
        # BlockingQueue::pop logs this when the prefetch worker hasn't filled the queue yet.
        text = re.sub(r"(?m)^Waiting for data\n", "", text)
        return re.sub(
            r"(?m)^(Iteration \d+) \([\d.eE+-]+ iter/s, [\d.eE+-]+s/(\d+ iters\)), loss = ",
            r"\1 (<rate> iter/s, <time>s/\2, loss = ",
            text,
        )
    return text


def normalize_diagnostic(line):
    return re.sub(
        r"/tmp/httpstan_[a-z0-9_]{8}/(?=model_[a-z0-9_]+\.stan')", "/tmp/httpstan_<id>/", line
    )


def evidence(directory, result, solution):
    if solution:
        log = (directory / "run.log").read_bytes().decode()
        cases = re.findall(r"(?m)^.*?test_outputs\.py::(\S+) (PASSED|FAILED|ERROR|SKIPPED)\b", log)
        summaries = PYTEST_SUMMARY.findall(log)
        if (
            not cases
            or [n for n, _ in summaries] != [str(len(cases))]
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
        warning_count = summaries[0][1]
        warnings = [f"pytest warnings: {warning_count}"] if warning_count else []
        rejected = log[: start.start()].count(
            "The current Metropolis proposal is about to be rejected"
        )
        if rejected:
            warnings.append(f"Stan proposal rejection diagnostics: {rejected}")
        return log, terminal(log[start.start() :]), (diagnostics, cases), warnings
    data = json.loads((directory / "replay.json").read_bytes())
    calls = data["calls"]
    if not calls or len(calls) != result["calls"]:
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
    # Scrolled-off diagnostics are evidence, but the pane alone cannot prove a signal.
    first_seen = {}
    for i, call in enumerate(calls, 1):
        for label, pattern in (("crash", CRASH), ("syntax", SYNTAX), ("compiler", COMPILER)):
            for match in pattern.finditer(call["terminal"]):
                first_seen.setdefault((label, match.group()), i)
    warnings = [
        f"call {i}: {label} diagnostic: {message}" for (label, message), i in first_seen.items()
    ]
    last_command = next((c for c in reversed(calls) if c["function_name"] == "bash_command"), None)
    if last_command and "shell_status" not in last_command and not SHELL_END.search(frame):
        warnings.append("no final shell prompt or exit status; completion unconfirmed")
    return frame, terminal(frame), checkpoints, warnings


def expected_cases(source, config):
    names = []
    for node in ast.parse(source).body:
        if not isinstance(node, ast.FunctionDef) or not node.name.startswith("test_"):
            continue
        if "solution_parameters" in config:
            names.extend(f"{node.name}[{value}]" for value in config["solution_parameters"])
            continue
        # pytest applies stacked decorators from the innermost outwards.
        axes = []
        for mark in reversed(node.decorator_list):
            if (
                not isinstance(mark, ast.Call)
                or ast.unparse(mark.func) != "pytest.mark.parametrize"
            ):
                continue
            if len(mark.args) != 2 or mark.keywords:
                raise ValueError("unsupported pytest parameter options")
            values = ast.literal_eval(mark.args[1])
            if (
                not isinstance(values, (list, tuple))
                or not values
                or any(type(v) not in (int, bool) for v in values)
            ):
                raise ValueError("expected nonempty integer or boolean pytest parameters")
            axes.append(values)
        if not axes:
            names.append(node.name)
        else:
            names.extend(
                f"{node.name}[{'-'.join(map(str, args))}]" for args in itertools.product(*axes)
            )
    return sorted(names)


def verify(folder, config, strict=False):
    summary = json.loads((folder / "summary.json").read_bytes())
    mode = summary.get("mode", "default")
    solution = mode == "solution"
    outputs = config["outputs"] + (config.get("solution_outputs", []) if solution else [])
    if "checked-replay.sh" in summary["inputs"]:
        outputs += config["checked_replay"][summary["trial"]]
    if summary["number"] != config["number"] or not outputs:
        raise ValueError("wrong task or output list; rerun with current configuration")
    runs = {r["backend"]: r for r in summary["runs"]}
    if summary.get("error") or len(summary["runs"]) != 3 or set(runs) != set(ARMS):
        raise ValueError("need one complete three-backend attempt")
    report = {
        "record": str(folder),
        "trial": summary["trial"],
        "mode": mode,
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
        tests = expected_cases(source, config)
    for arm in ARMS:
        r = runs[arm]
        directory = folder / arm
        if not r["complete"] or r.get("error") or r["exit"] != 0 or r["calls"] != expected:
            errors.append(f"{arm}: incomplete or failed execution")
            continue
        try:
            text, normalized, states, warnings = evidence(directory, r, solution)
            report["warnings"].extend(f"{arm}: {message}" for message in warnings)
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
            normalized_states = states
            if solution:
                diagnostics, cases = states
                normalized_states = ([normalize_diagnostic(line) for line in diagnostics], cases)
            items.setdefault("checkpoints", {})[arm] = (states, normalized_states)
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
    report["vs_docker"] = {}
    for arm in ARMS[1:]:
        outcomes = {check[arm] for check in report["checks"].values()}
        if "different" in outcomes:
            outcome = "different"
        elif "unverified" in outcomes or summary["outputs"] != outputs:
            outcome = "unverified"
        elif "equivalent" in outcomes:
            outcome = "equivalent"
        else:
            outcome = "exact"
        report["vs_docker"][arm] = outcome
    report["consistent"] = not errors
    return report


def attempts(paths, round_id=None):
    """Yield three-backend attempts newest first, including incomplete ones."""
    for path in sorted(paths, key=lambda p: (p.stat().st_mtime_ns, p), reverse=True):
        data = json.loads(path.read_bytes())
        if round_id and data.get("round") != round_id:
            continue
        if data["selection"] != "all" or data.get("mode") == "solution":
            continue
        if tuple(data.get("backends", ARMS)) == ARMS:
            yield path.parent, data


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--strict", action="store_true", help="require exact bytes and terminal output"
    )
    parser.add_argument(
        "--record", type=Path, help="explicit run, solution, sync or batch directory"
    )
    args = parser.parse_args()
    task = Path(sys.argv[0]).absolute().parent.resolve()
    try:
        config = json.loads((task / "task.json").read_text())
        if str(config["number"]) != task.name:
            raise ValueError("task number does not match directory")
        work = task / ".work"
        if args.record:
            folder = args.record.resolve()
            if not folder.is_relative_to(work.resolve()):
                raise ValueError("record must be under this task's .work directory")
        else:
            latest = next(attempts(work.glob("*/summary.json"), os.getenv("TB_ROUND")), None)
            if latest is None:
                raise ValueError("no three-backend record; run test.sh first")
            folder, _ = latest
        if folder.name.startswith("batch-"):
            trials = json.loads((task / "trajectories/manifest.json").read_text())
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
