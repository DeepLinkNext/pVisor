#!/bin/bash
set -euo pipefail
bash /inputs/guest-replay.sh "$@" --hold-paste-client call_21_8
python3 -B - <<'PY'
import json
from pathlib import Path

calls = json.loads(Path("/tmp/replay.json").read_bytes())["calls"]
# A slow filesystem search must finish before the final four queries.
last = calls[-5:]
if [c["tool_call_id"] for c in last] != [
    "call_21_8", "call_22_1", "call_22_2", "call_22_3", "call_22_4"
] or any("shell_status" not in c for c in last):
    raise SystemExit("Unconfirmed final search or query")
if last[-1]["shell_status"] != 0 or last[-1]["terminal"].splitlines()[-2] not in (
    "none", "int VID_ functions found?"
):
    raise SystemExit("Missing final query result")
PY
