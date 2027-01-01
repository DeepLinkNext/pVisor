"""Report committed Scrut document changes without executing or approving cases."""

import argparse
import html
import json
import os
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path, PurePosixPath

CASES = ":(top,glob)tests/spec/*/S-*.md"
DIFF = ("diff", "--no-ext-diff", "--no-textconv", "--ignore-submodules=none", "--find-renames")
SUMMARY_BYTES = 950_000  # Actions allows 1 MiB per step.


def git(*args):
    return subprocess.check_output(["git", *args], input=b"", stderr=subprocess.PIPE)


def resolve(revision):
    try:
        oid = git("rev-parse", "--verify", "--end-of-options", revision + "^{object}")
    except subprocess.CalledProcessError:
        sys.exit(f"Scrut diff unavailable: cannot resolve {revision!r}; fetch both revisions")
    return oid.decode().strip()


def github_range():
    name = os.environ["GITHUB_EVENT_NAME"]
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
    if name == "pull_request":
        pr = event["pull_request"]
        head = resolve(pr["head"]["sha"])
        base = git("merge-base", resolve(pr["base"]["sha"]), head).decode().strip()
        return "PR merge base", base, head
    if name == "push":
        head = resolve(event["after"])
        if event["before"] != "0" * 40:
            return "Push", resolve(event["before"]), head
        label = "New branch"
    elif name == "workflow_dispatch":
        head = resolve(os.environ["GITHUB_SHA"])
        parents = git("rev-list", "--parents", "-n1", head).decode().split()
        if len(parents) > 1:
            return "Manual run, first parent", parents[1], head
        label = "Root commit"
    else:
        raise ValueError("unsupported event")
    empty = git("hash-object", "-t", "tree", "--stdin").decode().strip()
    return f"{label}, empty tree", empty, head


def changes(base, head):
    records = git(*DIFF, "--name-status", "-z", base, head, "--", CASES)
    fields = iter(os.fsdecode(records).split("\0")[:-1])
    pending = defaultdict(list)
    for status in fields:
        path = next(fields)
        if status in ("A", "D"):
            pending[PurePosixPath(path).name].append((status, path))
        elif status.startswith("R"):
            target = next(fields)
            same_id = PurePosixPath(path).name == PurePosixPath(target).name
            kind = "Moved" if same_id else f"Possible ID rename ({int(status[1:])}% similar)"
            yield kind, [path, target]
        else:
            yield "Modified", [path]

    # A rewrite can fall below Git's similarity threshold even with a stable ID.
    for entries in pending.values():
        if len(entries) == 2 and {status for status, _ in entries} == {"A", "D"}:
            paths = dict(entries)
            yield "Moved", [paths["D"], paths["A"]]
        else:
            for status, path in entries:
                yield "Added" if status == "A" else "Deleted", [path]


def cues(patch):
    """Flag changed lines in the fixture vocabulary, not Markdown structure."""
    labels = set()
    references = {"+": set(), "-": set()}
    in_hunk = False
    for line in patch.split("\n"):
        if line.startswith("diff --git "):
            in_hunk = False
        elif line.startswith("@@"):
            in_hunk = True
        if not in_hunk or not line.startswith(("+", "-")):
            continue
        text = line[1:]
        references[line[0]].update(re.findall(r"\bS-[\w-]+", text))
        if text.startswith(("$ ", ">")):
            labels.add("commands/assertions")
        elif text.startswith(("PASS ", "XFAIL ", "(PASS|XFAIL)")):
            labels.add("expected outcome")
        else:
            labels.add("claim/other text")
        if "--xfail-" in text:
            labels.add("XFAIL platform/reason")
    if references["+"] != references["-"]:
        labels.add("ID references")
    return ", ".join(sorted(labels))


def document_diff(base, head, paths):
    patch = git("--literal-pathspecs", *DIFF, "--no-color", "--text", base, head, "--", *paths)
    if not patch:
        raise ValueError("missing patch")
    text = patch.decode(errors="backslashreplace")
    return "".join(c if c.isprintable() or c in "\n\t" else repr(c)[1:-1] for c in text)


def report(label, base, head, github):
    rows = sorted(changes(base, head), key=lambda item: item[1])
    header = (
        f"### Scrut specification changes: {len(rows)}\n\n"
        f"{label}: `{base}` → `{head}`\n\n"
        "Raw document diff. Labels are review cues, not semantic judgments. "
        "No case execution or approval.\n\n"
    )
    sections = []
    available = SUMMARY_BYTES
    truncated = False
    for kind, paths in rows:
        patch = document_diff(base, head, paths)
        title = f"{kind}: " + " → ".join(repr(path) for path in paths)
        if hints := cues(patch):
            title += f" — {hints}"
        if not github:
            sections.append(f"{title}\n{patch}\n")
            continue
        title = html.escape(title)
        section = (
            f"<details><summary>{title}</summary>\n\n"
            f"<pre>{html.escape(patch)}</pre>\n\n</details>\n\n"
        )
        if len(section.encode()) > available:
            truncated = True
            section = f"<p>{title} (patch omitted)</p>\n\n"
        available -= len(section.encode())
        if available < 0:
            break
        sections.append(section)
    if truncated:
        header += (
            "**Summary truncated.** Full diff: "
            f"`python3 -I scripts/ci/scrut_spec_diff.py --base {base} --head {head}`\n\n"
        )
    return header + "".join(sections)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--base", help="Compare from this revision")
    mode.add_argument(
        "--github", action="store_true", help="Use the Actions event and step summary"
    )
    parser.add_argument("--head", help="Compare to this revision (default: HEAD)")
    args = parser.parse_args()
    if args.github and args.head is not None:
        parser.error("--head requires --base")
    try:
        if args.github:
            label, base, head = github_range()
        else:
            label, base = "Committed range", resolve(args.base)
            head = resolve("HEAD" if args.head is None else args.head)
        result = report(label, base, head, args.github)
        if args.github:
            with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
                summary.write(result)
        else:
            sys.stdout.write(result)
    except (KeyError, ValueError, TypeError, OSError, subprocess.CalledProcessError) as error:
        sys.exit(f"Scrut diff unavailable ({type(error).__name__}); check event and Git history")


if __name__ == "__main__":
    main()
