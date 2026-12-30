"""Exercise reviewed selection offline. Only the synthetic temporary project is used."""

import argparse
import json
import os
import subprocess
import tempfile
from pathlib import Path


def prepare(root):
    project, stage = root / "project", root / "stage"
    project.mkdir()
    (project / "obsolete.txt").write_text("obsolete\n")
    repo = Path(__file__).resolve().parents[3]
    subprocess.run(
        [
            "cargo",
            "run",
            "--quiet",
            "--locked",
            "--offline",
            "-p",
            "pvisor",
            "--example",
            "approval_stage",
            "--",
            root.resolve(),
        ],
        cwd=repo,
        check=True,
    )
    for lock in ("lease.lock", "session.lock"):
        (stage / lock).touch(mode=0o600)

    return project, stage


def exercise(binary, root, execute):
    project, stage = prepare(root)

    def call(command, *flags, expected=0):
        result = subprocess.run(
            [binary, command, stage, "--json", *flags],
            cwd=project,
            env={**os.environ, "PVISOR_RUN_HOME": str(root / "runs"), "HOME": str(root)},
            capture_output=True,
            text=True,
            timeout=15,
        )
        if result.returncode != expected:
            raise RuntimeError(f"{command}: exit {result.returncode}: {result.stderr}")
        return json.loads(result.stdout)

    review = call("review")
    token = review.get("review_context", {}).get("review_id")
    if not token:
        raise RuntimeError("No review ID. Stop and inspect review --history.")
    selection = ("--path", "obsolete.txt")
    preview = call("apply", "--reviewed", token, *selection, "--dry-run", "--json-diff")
    if (
        preview["status"] != "ready"
        or preview["scope"]["target"] != str(project)
        or preview["source"]["stage"] != str(stage)
        or preview["plan"] != token
        or [entry["path"] for entry in preview["selected"]] != ["obsolete.txt"]
        or preview["required"]
        or not preview.get("approval_id")
    ):
        raise RuntimeError("Missing or unexpected approval evidence")
    print("Offline demo: temporary project, no workload launched.")
    print("Selected: delete obsolete.txt. Leave notes.txt staged.")
    print(preview["diff"])
    approved = preview["approval_id"]
    changed = call("apply", "--approved", approved, "--all", "--dry-run", expected=3)
    if changed["status"] != "blocked":
        raise RuntimeError("Broader selection was not blocked")
    print("Changed selection refused.")
    if not execute:
        print("Preview only. No task launched, no files applied.")
        return
    if input("Approve only the deletion shown above? Type DELETE: ") != "DELETE":
        return
    receipt = call("apply", "--approved", approved, *selection)
    if (
        receipt["status"] != "applied"
        or receipt["execution"]["recovery_required"]
        or not receipt["execution"]["ledger_confirmed"]
        or receipt["remaining"]["in_scope"] != 1
        or (project / "obsolete.txt").exists()
        or (project / "notes.txt").exists()
    ):
        raise RuntimeError("Unconfirmed result. Stop and inspect the history.")
    history = call("review", "--history")
    remaining = call("review")
    changes = remaining["filesystem"]["changes"]
    if (
        history["summary"]["pending"] != 0
        or history["summary"]["committed"] != 1
        or history["batches"][0]["apply_id"] != receipt["execution"]["apply_id"]
        or [entry["path"] for entry in changes] != ["notes.txt"]
    ):
        raise RuntimeError("Batch or remaining inventory differs from the approved outcome")
    print("Confirmed: obsolete.txt deleted. Remaining candidate: notes.txt.")
    print("The temporary project will now be removed.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("--execute", action="store_true", help="prompt before demo deletion")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as directory:
        exercise(args.binary.resolve(strict=True), Path(directory).resolve(), args.execute)
