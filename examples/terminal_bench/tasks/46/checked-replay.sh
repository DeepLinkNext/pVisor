#!/bin/bash
set -euo pipefail

# The pinned image already satisfies the repaired requirements.
export PIP_NO_INDEX=1 PIP_DISABLE_PIP_VERSION_CHECK=1
bash /inputs/guest-replay.sh "$@"

python3 -B - <<'PY'
import csv
import json
from pathlib import Path
from statistics import mean

calls = json.loads(Path("/tmp/replay.json").read_bytes())["calls"]
# Require every command from cd /app through grep, not the exploratory tree.
for call in calls[5:15]:
    if call.get("shell_status") != 0:
        raise SystemExit(f"Missing or failed shell checkpoint: {call['tool_call_id']}")

with Path("/app/climate_analyzer/sample_data/climate_data.csv").open(encoding="utf-8", newline="") as f:
    rows = list(csv.DictReader(f))
expected = []
for station in ("101", "102"):
    value = mean(float(r["temperature"]) for r in rows if r["station_id"] == station)
    expected.append(f"Station {station} mean temperature: {value:.1f}°C")

# Only the unpiped run after pip install counts, not earlier scrollback.
run = calls[12]
_, command, output = run["terminal"].rpartition("python3 analyze_climate_modern.py 2>&1\n")
if run["tool_call_id"] != "call_2_4" or not command:
    raise SystemExit("Missing direct analysis command")
actual = output.splitlines()[:-1]  # Exclude the synchronized shell prompt.
if actual != expected:
    raise SystemExit(f"Expected {expected}, got {actual}")
Path("/tmp/station-means.txt").write_text("\n".join(actual) + "\n", encoding="utf-8")
PY
