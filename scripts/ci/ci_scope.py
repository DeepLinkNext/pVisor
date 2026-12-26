"""Plan independent PR checks. Missing evidence always costs a run, never a pass."""

import json
import os
import subprocess
from pathlib import Path
from urllib.parse import urlencode

JOBS = {
    "benchmark": {
        "Build benchmark / main",
        "Build benchmark / candidate",
        "VM guest regression gate",
        "VM io regression gate",
        "VM startup regression gate",
        "Process and Run Bundle report",
    },
    "core": {"macOS / macOS Core"},
    "runtime": {"macOS / macOS Runtime"},
}


def affected(path):
    # Exempt known non-inputs rather than silently ignoring new source trees.
    if path.startswith(("docs/", "scripts/docs/", "tests/unit/")) or path in {
        "README.md",
        "README.zh-CN.md",
        "CHANGELOG.md",
        "CONTRIBUTING.md",
        "SECURITY.md",
        "AGENTS.md",
        ".github/workflows/docs.yml",
        ".github/workflows/retry-macos.yml",
        "scripts/ci/retry_macos.py",
        "scripts/ci/ci_scope.py",
    }:
        return set()
    if path.startswith(("benchmark/", "scripts/ci/vm_guest_")) or path in {
        ".github/workflows/vm-guest-comment.yml",
        ".github/workflows/pvisor-benchmark.yml",
    }:
        return {"benchmark"}
    if path.startswith(("plugins/", ".github/actions/test-agent-plugins/")):
        return {"core"}
    if path.startswith(".github/actions/test-feature-native/"):
        return {"runtime"}
    if path.startswith("tests/") or path in {
        ".github/workflows/macos.yml",
        ".github/workflows/ci.yml",
    }:
        return {"core", "runtime"}
    parts = path.split("/")
    if len(parts) >= 4 and parts[0] in {"apps", "crates"} and parts[2] == "tests":
        if parts[1] in {"cli", "pvisor", "pvisor-vm"}:
            return {"runtime"}
        return {"core"}
    return set(JOBS)


def changes(before, after):
    paths = subprocess.check_output(
        ["git", "diff", "--no-renames", "--name-only", "-z", before, after, "--"]
    )
    result = set()
    for path in os.fsdecode(paths).split("\0"):
        if path:
            result.update(affected(path))
    return result


def api(path):
    return json.loads(subprocess.check_output(["gh", "api", path], timeout=15))


def plan(event, current_id, attempt=1):
    pr = event["pull_request"]
    base, head = pr["base"]["sha"], pr["head"]["sha"]
    # The benchmark baseline and the base actually merged into the checkout
    # can differ. Both must match before reusing a previous measurement.
    merged_base = subprocess.check_output(["git", "rev-parse", "HEAD^1"], text=True).strip()
    needed = changes(merged_base, "HEAD")
    if not needed:
        return {}, needed
    repo = f"repos/{event['repository']['full_name']}/actions"
    query = urlencode({"event": "pull_request", "branch": pr["head"]["ref"], "per_page": 15})
    runs = api(f"{repo}/workflows/pvisor-benchmark.yml/runs?{query}")["workflow_runs"]
    # GitHub's pull_requests[].base.sha can change after a run. The planner
    # step records the exact benchmark baseline selected at dispatch instead.
    reuse = {}
    pending = needed.copy()

    def inspect(path, url, *, same_run=False):
        jobs = api(f"{repo}/{path}/jobs?per_page=100")
        if jobs["total_count"] != len(jobs["jobs"]):
            pending.clear()
            return
        if not same_run and not any(
            step["name"] == f"Select checks / base {base}" and step["conclusion"] == "success"
            for job in jobs["jobs"]
            if job["name"] == "Repository cleanliness"
            for step in job["steps"]
        ):
            pending.clear()
            return
        for group in pending.copy():
            checks = [job for job in jobs["jobs"] if job["name"] in JOBS[group]]
            if not checks or all(job["conclusion"] == "skipped" for job in checks):
                continue
            # Never look past a failed or incomplete attempt for an older pass.
            pending.remove(group)
            if {job["name"] for job in checks} == JOBS[group] and all(
                job["conclusion"] == "success" for job in checks
            ):
                reuse[group] = url

    # A full re-run also reruns the planner. A single-job retry does not.
    for number in range(attempt - 1, max(0, attempt - 5), -1):
        if not pending:
            break
        path = f"runs/{current_id}/attempts/{number}"
        inspect(
            path,
            f"{os.environ['GITHUB_SERVER_URL']}/{event['repository']['full_name']}/actions/{path}",
            same_run=True,
        )

    for run in runs:
        if not pending:
            break
        if (
            run["id"] >= current_id
            or run["head_repository"] is None
            or run["head_repository"]["id"] != pr["head"]["repo"]["id"]
        ):
            continue
        previous = run["head_sha"]
        ancestor = subprocess.run(["git", "merge-base", "--is-ancestor", previous, head])
        if ancestor.returncode == 1:
            continue
        ancestor.check_returncode()
        pending -= changes(previous, head)
        if not pending:
            break
        merges = {
            ref["sha"]
            for ref in run.get("referenced_workflows", [])
            if ref.get("ref") == f"refs/pull/{pr['number']}/merge"
        }
        if len(merges) != 1:
            break
        commit = api(f"repos/{event['repository']['full_name']}/git/commits/{merges.pop()}")
        if [parent["sha"] for parent in commit["parents"]] != [merged_base, previous]:
            break
        inspect(f"runs/{run['id']}", run["html_url"])
    return reuse, needed


def main():
    reuse, needed = {}, set(JOBS)
    if os.environ["GITHUB_EVENT_NAME"] == "pull_request":
        event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
        try:
            reuse, needed = plan(
                event, int(os.environ["GITHUB_RUN_ID"]), int(os.environ["GITHUB_RUN_ATTEMPT"])
            )
        except (OSError, subprocess.SubprocessError, KeyError, ValueError, TypeError) as error:
            print(
                f"::warning::Unable to verify CI scope ({type(error).__name__}); running all checks"
            )
    with (
        open(os.environ["GITHUB_OUTPUT"], "a") as output,
        open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary,
    ):
        for group in JOBS:
            run = group in needed and group not in reuse
            print(f"{group}={str(run).lower()}", file=output)
            reason = "run" if run else "no relevant changes"
            if group in reuse:
                reason = f"[previous passing checks]({reuse[group]})"
            print(f"- {group}: {reason}", file=summary)


if __name__ == "__main__":
    main()
