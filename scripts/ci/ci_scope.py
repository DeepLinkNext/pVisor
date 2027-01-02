"""Plan independent PR checks. Missing evidence always costs a run, never a pass."""

import argparse
import json
import os
import runpy
import subprocess
import sys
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
    "windows": {
        f"Product tests / Windows / {job}"
        for job in (
            "MSVC build and contracts",
            "Build repository firmware for WHP",
            "WHP / smoke",
            "WHP / vm-api",
            "WHP / containers",
            "Qualify exact Windows candidate",
        )
    },
}


PREFLIGHT = {"checks", "rust-core", "rust-gateway", "python", "agent-plugins"}
PRODUCT = {
    "linux-kernel",
    "linux-firmware",
    "linux-product",
    "rust-test",
    "cli-test",
    "feature-native",
    "spec-fixtures",
    "feature-cases",
    "podman-contracts",
    "gateway-features",
    "native-components",
    "linux-compat",
    "firmware",
    "pvisor-isolation-regression",
    "windows",
    "root-stage",
    "wal-cold-scan",
}
FULL = PREFLIGHT | PRODUCT | JOBS.keys() | {"scripts", "benchmark-tools", "docs"}
RUNTIME = FULL - {"docs", "agent-plugins", "benchmark-tools", "scripts", "firmware"}
RUST_TEST_PACKAGES = {"pvisor", "pvisor-vm"}
RUNTIME_USERS = {
    "cli-test",
    "feature-native",
    "feature-cases",
    "podman-contracts",
    "gateway-features",
    "rust-test",
}
GUEST_USERS = {"linux-product", "pvisor-isolation-regression", "native-components", "linux-compat"}
KERNEL_USERS = {"root-stage", "wal-cold-scan"}


def select(path):
    if path.startswith(("docs/", "scripts/docs/")) or path == ".github/workflows/docs.yml":
        return {"docs"}
    if path in {
        "README.md",
        "README.zh-CN.md",
        "CHANGELOG.md",
        "CONTRIBUTING.md",
        "SECURITY.md",
        "AGENTS.md",
    }:
        return set()
    if path in {".github/workflows/retry-macos.yml", "scripts/ci/retry_macos.py"}:
        return {"python"}
    if path == "tests/unit/test_docs.py":
        return {"docs", "python"}
    if path.startswith("tests/unit/"):
        if path.endswith(("/test_vm_api_contract.py", "/test_windows_container_contract.py")):
            return {"python", "windows"}
        return {"python"}
    if path.startswith(("benchmark/", "scripts/ci/vm_guest_")) or path in {
        ".github/workflows/vm-guest-comment.yml",
    }:
        jobs = {"benchmark", "benchmark-tools", "python"}
        if path.startswith("benchmark/"):
            jobs.add("docs")
        if path.startswith("benchmark/filesystem/") or path in {
            "benchmark/REGISTRY.md",
            "benchmark/criterion/Cargo.toml",
        }:
            jobs.add("wal-cold-scan")
        return jobs
    if path.startswith(("plugins/", ".github/actions/test-agent-plugins/")):
        return {"core", "agent-plugins", "cli-test", "python"}
    if path.startswith(".github/actions/test-feature-native/"):
        return {"runtime", "feature-native"}
    if path == ".github/workflows/macos.yml":
        return {"core", "runtime", "python"}
    if path.startswith("tests/podman/"):
        return {"podman-contracts", "python"}
    if path.startswith("tests/spec/") and Path(path).match("tests/spec/*/S-*.md"):
        return {"feature-cases", "core"}
    if path.startswith("examples/"):
        return {"python", "pvisor-isolation-regression"}
    if path.startswith("guest/kernel/"):
        return RUNTIME
    parts = path.split("/")
    if len(parts) >= 4 and parts[0] in {"apps", "crates", "guest"} and parts[2] == "tests":
        owner = parts[1]
        common = {"checks", "python", "windows"}
        if owner == "cli":
            return common | {
                "runtime",
                "cli-test",
                "feature-native",
                "gateway-features",
                "pvisor-isolation-regression",
                "root-stage",
            }
        if owner in RUST_TEST_PACKAGES:
            return common | {
                "runtime",
                "rust-test",
                "gateway-features",
                "root-stage",
                "wal-cold-scan",
            }
        if owner == "shim":
            return common | {"core", "native-components"}
        if owner == "pvisor-linux-compat":
            return common | {"linux-compat"}
        if owner == "pvisor-gateway":
            return common | {"core", "rust-gateway"}
        if owner in {
            "agent",
            "pvisor-init",
            "pvisor-containers",
            "pvisor-core",
            "pvisor-overlay-core",
            "pvisor-overlayfs",
            "pvisor-overlaynet",
            "replay",
        }:
            jobs = common | {"core", "rust-core"}
            if owner == "pvisor-init":
                jobs.add("root-stage")
            if owner in {"pvisor-overlayfs", "pvisor-overlay-core"}:
                jobs.add("wal-cold-scan")
            return jobs
    if path.startswith("tests/"):
        return FULL - {"benchmark"}
    # New trees, shared inputs and product changes retain broad runtime coverage.
    return FULL


def affected(path):
    return select(path) & JOBS.keys()


def consumers(paths, packages):
    owners = {
        Path(p["manifest_path"]).parent.relative_to(Path.cwd()).as_posix(): p["name"]
        for p in packages
    }
    selected = {owners["/".join(path.split("/")[:2])] for path in paths}
    while True:
        more = {
            p["name"] for p in packages if any(d["name"] in selected for d in p["dependencies"])
        }
        if more <= selected:
            return selected
        selected.update(more)


def execution_plan(paths=None, reuse=None):
    sources = {
        path
        for path in paths or ()
        if path.startswith(("apps/", "crates/", "guest/pvisor-init/"))
        and (path.split("/", 2)[-1].startswith("src/") or path.split("/", 2)[-1] == "README.md")
    }
    jobs = FULL.copy() if paths is None else set().union(*(select(p) for p in paths - sources))
    packages = []
    if sources and jobs != FULL:
        try:
            metadata = subprocess.check_output(
                ["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked"],
                timeout=20,
            )
            affected_packages = consumers(sources, json.loads(metadata)["packages"])
        except (OSError, subprocess.SubprocessError, KeyError, ValueError, TypeError):
            print("::warning::No dependency graph; retaining workspace checks", file=sys.stderr)
            jobs = FULL.copy()
        else:
            # A second path may independently require workspace lint or a runtime job.
            if "checks" not in jobs:
                packages = sorted(affected_packages)
            rust = RUNTIME.copy()
            if affected_packages == {"pvisor-linux-compat"}:
                rust = {"checks", "linux-compat", "python"}
            if "pvisor-shim" not in affected_packages:
                rust.discard("native-components")
            if affected_packages.isdisjoint(RUST_TEST_PACKAGES):
                rust.discard("rust-test")
            if not affected_packages & {
                "pvisor-cli",
                "pvisor-vm",
                "pvisor",
                "pvisor-init",
                "pvisor-overlayfs",
                "pvisor-overlay-core",
            }:
                rust -= {"root-stage", "wal-cold-scan"}
            if "pvisor-gateway" not in affected_packages:
                rust.discard("rust-gateway")
            jobs.update(rust)
    if "feature-cases" in jobs:
        jobs.add("spec-fixtures")
    if jobs & RUNTIME_USERS:
        jobs.add("linux-product")
    if jobs & GUEST_USERS:
        jobs.update({"linux-kernel", "linux-firmware"})
    if jobs & KERNEL_USERS:
        jobs.add("linux-kernel")
    jobs -= (reuse or {}).keys()
    features = []
    if "feature-cases" in jobs:
        discover = runpy.run_path("scripts/tasks/feature-matrix.py")["discover"]
        features = discover(Path("tests/spec"))
        if paths and all(Path(p).match("tests/spec/*/S-*.md") for p in paths):
            requested = {p.split("/")[2] for p in paths}
            if requested <= {row["feature"] for row in features}:
                features = [row for row in features if row["feature"] in requested]
    return {
        "preflight": sorted(jobs & PREFLIGHT),
        "product": sorted(jobs & PRODUCT),
        "features": {"include": features},
        "packages": packages,
        **{key: key in jobs for key in sorted(FULL - PREFLIGHT - PRODUCT)},
    }


def changed_paths(before, after):
    paths = subprocess.check_output(
        ["git", "diff", "--no-renames", "--name-only", "-z", before, after, "--"]
    )
    return set(os.fsdecode(paths).split("\0")) - {""}


def changes(before, after):
    return set().union(*(affected(path) for path in changed_paths(before, after)))


def api(path):
    return json.loads(subprocess.check_output(["gh", "api", path], timeout=15))


def baseline_run(event, paths):
    """Only a successful main push can supply the PR's exact release baseline."""
    base = event["pull_request"]["base"]
    if base["ref"] != "main" or any(
        path.startswith((".github/", ".cargo/", "scripts/packaging/", "tasks/"))
        or path in {"rust-toolchain.toml", "mise.toml", "mise.lock", "uv.lock", "pyproject.toml"}
        for path in paths
    ):
        return None
    repo = event["repository"]
    query = urlencode(
        {"event": "push", "branch": "main", "head_sha": base["sha"], "status": "success"}
    )
    runs = api(f"repos/{repo['full_name']}/actions/workflows/pvisor-benchmark.yml/runs?{query}")
    for run in runs["workflow_runs"]:
        if (
            run["event"] == "push"
            and run["head_branch"] == "main"
            and run["head_sha"] == base["sha"]
            and run["head_repository"]["id"] == repo["id"]
            and run["conclusion"] == "success"
        ):
            return run["id"]
    return None


def plan(event, current_id, attempt=1, *, paths=None):
    pr = event["pull_request"]
    base, head = pr["base"]["sha"], pr["head"]["sha"]
    # The benchmark baseline and the base actually merged into the checkout
    # can differ. Both must match before reusing a previous measurement.
    merged_base = subprocess.check_output(["git", "rev-parse", "HEAD^1"], text=True).strip()
    needed = (
        changes(merged_base, "HEAD")
        if paths is None
        else set().union(*(affected(p) for p in paths))
    )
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
            if (
                len(checks) == len(JOBS[group])
                and {job["name"] for job in checks} == JOBS[group]
                and all(job["conclusion"] == "success" for job in checks)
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
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--base", help="Preview the committed changes from this revision to HEAD")
    mode.add_argument("--github", action="store_true", help="Use the Actions event and history")
    args = parser.parse_args()
    paths = None
    reuse = {}
    if args.base:
        paths = changed_paths(args.base, "HEAD")
    elif args.github:
        event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text())
        try:
            if os.environ["GITHUB_EVENT_NAME"] == "pull_request":
                paths = changed_paths("HEAD^1", "HEAD")
                reuse, _ = plan(
                    event,
                    int(os.environ["GITHUB_RUN_ID"]),
                    int(os.environ["GITHUB_RUN_ATTEMPT"]),
                    paths=paths,
                )
            elif os.environ["GITHUB_EVENT_NAME"] == "push" and event["before"].strip("0"):
                paths = changed_paths(event["before"], "HEAD")
        except (OSError, subprocess.SubprocessError, KeyError, ValueError, TypeError) as error:
            paths = None
            print(
                f"::warning::Unable to verify CI scope ({type(error).__name__}); running all checks"
            )
    result = execution_plan(paths, reuse)
    if not args.github:
        print(json.dumps(result))
        return
    if (
        result["benchmark"]
        and paths is not None
        and os.environ["GITHUB_EVENT_NAME"] == "pull_request"
    ):
        try:
            result["baseline"] = baseline_run(event, paths)
        except (OSError, subprocess.SubprocessError, KeyError, ValueError, TypeError):
            print("::warning::Baseline lookup unavailable; building both revisions")
    with (
        open(os.environ["GITHUB_OUTPUT"], "a") as output,
        open(os.environ["GITHUB_STEP_SUMMARY"], "a") as summary,
    ):
        print(f"plan={json.dumps(result)}", file=output)
        print("### CI plan", file=summary)
        for key, value in result.items():
            if key == "features":
                value = [row["feature"] for row in value["include"]]
            if isinstance(value, list):
                value = ", ".join(value) or "—"
            print(f"- {key}: {value}", file=summary)
        for group, url in reuse.items():
            print(f"- {group}: [previous passing checks]({url})", file=summary)


if __name__ == "__main__":
    main()
