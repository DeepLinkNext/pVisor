"""Match Docker CLI shard selections to native Bats TAP and Go JSON events."""

import hashlib
import json
import re
import sys
from pathlib import Path


def lines(path):
    with path.open(encoding="utf-8", newline="\n") as stream:
        for number, line in enumerate(stream, 1):
            if not line.endswith("\n") or "\r" in line:
                raise ValueError(f"{path}:{number}: malformed or truncated record")
            yield line[:-1]


def local_titles(directory):
    # Bats --count does not list titles. Match literal declarations, not shell output.
    declaration = re.compile(r"""^\s*@test\s+(['"])(.+?)\1\s+\{""")
    for path in sorted(directory.glob("*.bats")):
        if path.name.startswith("."):
            continue
        for line in path.read_text().splitlines():
            if match := declaration.match(line):
                yield match[2]


def check_selection(names):
    if not names or not all(name.strip() for name in names) or len(names) != len(set(names)):
        raise ValueError("empty or duplicate contract selection")


def select(suite, logs, source=None):
    discovery = logs / "discovered.txt"
    if suite == "podman":
        selected = list(lines(Path(source)))
        for entry in selected:
            if not re.fullmatch(r'\d{3}-[\w-]+\.bats "[^"]+"', entry):
                raise ValueError(f"invalid Podman selection: {entry!r}")
    elif suite == "bats":
        selected = list(local_titles(Path(source)))
        if list(lines(discovery)) != [str(len(selected))]:
            raise ValueError("bats --count disagrees with the local @test titles")
    else:
        rows = list(lines(discovery))
        if not rows or not re.fullmatch(r"ok\s+command-line-arguments\s+\d+(\.\d+)?s", rows[-1]):
            raise ValueError("missing go test -list summary")
        names = rows[:-1]
        check_selection(names)
        if not all(re.fullmatch(r"Test\w*", name) for name in names):
            raise ValueError("invalid go test -list name")
        index = int(suite.removeprefix("go-"))
        selected = [
            name
            for name in names
            if int.from_bytes(hashlib.sha256(name.encode()).digest(), "big") % 2 == index
        ]
    check_selection(selected)
    (logs / "selected.txt").write_text("\n".join(selected) + "\n")
    if suite.startswith("go-"):
        (logs / "filter.txt").write_text("^(" + "|".join(selected) + ")$")


def bats_passes(report, count, podman):
    records = lines(report)
    if next(records, None) != f"1..{count}":
        raise ValueError(f"expected Bats plan 1..{count}")
    index = 0
    for record in records:
        if record.startswith("#"):
            continue
        index += 1
        prefix = f"ok {index} "
        if not record.startswith(prefix) or re.search(r"\s#\s*(skip|todo)\b", record, re.I):
            raise ValueError(f"expected Bats pass {index}, got {record!r}")
        title = record[len(prefix) :]
        if podman:
            filename, _, title = title.partition(" ")
            title = f'{filename} "{title}"'
        yield title


def unique_fields(fields):
    event = dict(fields)
    if len(event) != len(fields):
        raise ValueError("duplicate Go JSON field")
    return event


def invalid_constant(value):
    raise ValueError(f"invalid Go JSON constant: {value}")


def go_passes(report, selected):
    # None is the package; subtests are discovered by their own run events.
    state = {}
    for number, line in enumerate(lines(report), 1):
        event = json.loads(line, object_pairs_hook=unique_fields, parse_constant=invalid_constant)
        if not isinstance(event, dict) or event.get("Package") != "command-line-arguments":
            raise ValueError(f"{report}:{number}: invalid Go package event")
        action = event.get("Action")
        name = event.get("Test")
        if "Test" in event:
            if not isinstance(name, str) or name.partition("/")[0] not in selected:
                raise ValueError(f"{report}:{number}: unexpected Go test {name!r}")
            if "/" in name and state.get(name.partition("/")[0]) != "run":
                raise ValueError(f"{report}:{number}: orphan Go subtest {name!r}")
        if not state and action == "start" and name is None:
            state[None] = "run"
            continue
        if state.get(None) != "run":
            raise ValueError(f"{report}:{number}: event outside Go package run")
        current = state.get(name)
        if (
            action == "output"
            and current in ("run", "pause")
            and isinstance(event.get("Output"), str)
        ):
            continue
        if action == "run" and name and not current:
            state[name] = "run"
        elif action == "pause" and name and current == "run":
            state[name] = "pause"
        elif action == "cont" and name and current == "pause":
            state[name] = "run"
        elif action == "pass" and current == "run":
            state[name] = "pass"
            if name and "/" not in name:
                yield name
        else:
            raise ValueError(f"{report}:{number}: unexpected Go {action!r} for {name or 'package'}")
    if not state or any(status != "pass" for status in state.values()):
        raise ValueError("incomplete Go package, test or subtest")


def verify(suite, logs):
    selected = list(lines(logs / "selected.txt"))
    check_selection(selected)
    if suite.startswith("go-"):
        passed = list(go_passes(logs / "go.jsonl", set(selected)))
        matches = sorted(passed) == sorted(selected)
    else:
        passed = list(bats_passes(logs / "bats.tap", len(selected), suite == "podman"))
        matches = passed == selected
    if not matches:
        raise ValueError(f"{suite} inventory mismatch: expected {selected}, got {passed}")
    (logs / "passed.txt").write_text("\n".join(passed) + "\n")


if __name__ == "__main__":
    suite, directory, action, *args = sys.argv[1:]
    try:
        if action == "select":
            select(suite, Path(directory), *args)
        elif action == "verify":
            verify(suite, Path(directory))
        else:
            raise ValueError(f"unknown contract action: {action}")
    except (OSError, ValueError) as error:
        raise SystemExit(f"{suite}: {error}") from error
