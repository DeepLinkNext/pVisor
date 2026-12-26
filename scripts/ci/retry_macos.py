"""Retry unassigned macOS jobs, never a failed test or a cancelled workflow."""

import json
import os
import subprocess
import time
from pathlib import Path
from urllib.parse import urlencode

BACKOFF = (60, 180, 300)
MACOS_JOBS = {"macOS / macOS Core", "macOS / macOS Runtime"}
ALLOCATION_ERROR = "the job was not acquired by runner of type hosted even after multiple attempts"


def get(path):
    return json.loads(subprocess.check_output(["gh", "api", path], timeout=30))


def capacity_failures(repo, run):
    attempt = f"{repo}/actions/runs/{run['id']}/attempts/{run['run_attempt']}"
    failures = []
    page = 1
    while True:
        jobs = get(f"{attempt}/jobs?per_page=100&page={page}")["jobs"]
        for job in jobs:
            if job["conclusion"] in ("success", "skipped"):
                continue
            # The final gate reports the upstream failure.
            if job["name"] == "CI" and job["conclusion"] == "failure":
                continue
            if (
                job["name"] not in MACOS_JOBS
                or job["conclusion"] != "cancelled"
                or job["labels"] != ["macos-latest"]
                or job["runner_id"]
                or job["runner_name"]
                or job["steps"] != []
            ):
                return []
            check_id = int(job["check_run_url"].rsplit("/", 1)[1])
            annotations = get(f"{repo}/check-runs/{check_id}/annotations?per_page=100")
            if not any(
                a["annotation_level"] == "failure" and ALLOCATION_ERROR in a["message"].lower()
                for a in annotations
            ):
                return []
            failures.append(job["id"])
        if len(jobs) < 100:
            return failures
        page += 1


def is_current(repo, run):
    latest = get(f"{repo}/actions/runs/{run['id']}")
    if latest["run_attempt"] != run["run_attempt"] or latest["conclusion"] != "failure":
        return False
    source = run["head_repository"]
    if not source:
        return False
    # Fork runs can have an empty pull_requests array.
    query = urlencode({"state": "open", "head": f"{source['owner']['login']}:{run['head_branch']}"})
    pulls = get(f"{repo}/pulls?{query}")
    numbers = {p["number"] for p in run["pull_requests"]}
    matches = [
        p
        for p in pulls
        if (not numbers or p["number"] in numbers)
        and p["state"] == "open"
        and p["head"]["repo"]
        and p["head"]["repo"]["id"] == source["id"]
        and p["head"]["ref"] == run["head_branch"]
        and p["head"]["sha"] == run["head_sha"]
    ]
    return len(matches) == 1


def retry(repo, run):
    attempt = run["run_attempt"]
    if (
        run["event"] != "pull_request"
        or run["path"] != ".github/workflows/pvisor-benchmark.yml"
        or run["conclusion"] != "failure"
        or not 1 <= attempt <= len(BACKOFF)
    ):
        return
    jobs = capacity_failures(repo, run)
    if not jobs or not is_current(repo, run):
        print("No isolated allocation failure on a current PR.")
        return
    delay = BACKOFF[attempt - 1]
    print(f"Retry {attempt}: jobs {jobs} after {delay}s", flush=True)
    time.sleep(delay)
    if not is_current(repo, run):
        print("PR or run changed during backoff.")
        return
    # A job rerun includes its dependents. Submit both together if neither ran.
    target = f"jobs/{jobs[0]}/rerun" if len(jobs) == 1 else f"runs/{run['id']}/rerun-failed-jobs"
    subprocess.run(["gh", "api", "--method", "POST", f"{repo}/actions/{target}"], check=True)


if __name__ == "__main__":
    event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
    retry(f"repos/{os.environ['GITHUB_REPOSITORY']}", event["workflow_run"])
