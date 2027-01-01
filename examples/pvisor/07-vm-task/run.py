"""Framework-side example: submit a task and consume observations from a worker."""

import argparse
import json
import sys
from pathlib import Path

from executor import ExecutionError, execute, recover_cleanup

EXAMPLE = Path(__file__).resolve().parent


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--recover-cleanup", type=Path, metavar="RECORDS_DIR")
    args = parser.parse_args()
    try:
        if args.recover_cleanup:
            result = recover_cleanup(args.recover_cleanup)
            print(f"Cleanup: {result['cleanup_status']}")
            if result["cleanup_status"] != "completed" or "cleanup_record_error" in result:
                raise SystemExit("Cleanup not confirmed; inspect the retained records")
            return
        task = json.loads((EXAMPLE / "task.json").read_text())
        feedback = execute(task, EXAMPLE / "candidate.patch")
    except ExecutionError as error:
        # A real framework can retry or report an infrastructure error here.
        raise SystemExit(f"Execution error: {error}") from error

    # Return these observations to your Agent, evaluator or rollout collector.
    for step in feedback["steps"]:
        print(f"Step {step['step']}: exit_code={step['exit_code']}, timed_out={step['timed_out']}")
        print(step["stdout"].strip())
        if step["stderr"]:
            print(step["stderr"].strip())
    print(f"Session: {feedback['session_id']}; Execution: {feedback['execution_id']}")
    print(f"Results: {Path(feedback['records_dir']) / 'sample.json'}")
    if feedback["cleanup_status"] == "failed" or "cleanup_record_error" in feedback:
        print("Sample saved. Check stage cleanup; do not rerun the task.", file=sys.stderr)
    if any(s["exit_code"] != 0 or s["timed_out"] for s in feedback["steps"]):
        raise SystemExit("Tool feedback contains a failure; see the retained records")


if __name__ == "__main__":
    main()
