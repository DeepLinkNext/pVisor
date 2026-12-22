#!/bin/bash
set -euo pipefail

repo=/app/personal-site
master=$(git -C "$repo" rev-parse --verify refs/heads/master)
recover=$(git -C "$repo" rev-parse --verify '650dba4^{commit}')
bash /inputs/guest-replay.sh "$@"

cd "$repo"
git show -s --format='%H %T %P' HEAD > /tmp/merge.txt
python3 -B - <<'PY'
import json
from pathlib import Path

calls = json.loads(Path("/tmp/replay.json").read_bytes())["calls"]
shell = [c for c in calls if c["function_name"] == "bash_command"]
# Earlier retries include unresolved merges. From git ls-files -u through cleanup, require success.
for call in shell:
    status = call["shell_status"]
    if call["step_id"] >= 13 and status != 0:
        raise SystemExit(f"Failed recovery command: {call['tool_call_id']}")
if not any(c["tool_call_id"] == "call_14_2" and c["shell_status"] == 0 for c in shell):
    raise SystemExit("No successful git commit checkpoint")
PY

branch=$(git symbolic-ref HEAD)
parents=$(git show -s --format=%P HEAD)
if [[ $branch != refs/heads/master || $parents != "$master $recover" ]]; then
    echo "Unexpected merge: $branch parents $parents; expected master with $master $recover" >&2
    exit 1
fi
git diff --exit-code "$recover" HEAD -- _includes/about.md _layouts/default.html
git diff --exit-code HEAD --
