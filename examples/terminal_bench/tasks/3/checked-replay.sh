#!/bin/bash
set -euo pipefail

# Propagate merge_users.py failures through the recorded tee pipeline.
env SHELLOPTS=pipefail python3 -B /inputs/replay.py "$@" --pace-heredoc call_6_2 --confirmed-shell
python3 -B - <<'PY'
import json
from pathlib import Path

calls = json.loads(Path("/tmp/replay.json").read_bytes())["calls"]
# Missing row_count, inspect.py shadowing stdlib, and a not-yet-created merge script.
expected_errors = {"call_1_6": 1, "call_2_3": 1, "call_5_1": 2}
for call in calls:
    if call["function_name"] == "bash_command":
        key = call["tool_call_id"]
        if call.get("shell_status") != expected_errors.get(key, 0):
            raise SystemExit(f"Missing or unexpected shell status: {key}")
if calls[-3]["terminal"].splitlines()[-2] != "Conflict count matches.":
    raise SystemExit("Missing conflict count confirmation")
PY

python3 -B - <<'PY'
import csv
import json
from pathlib import Path

import pyarrow.parquet as pq

users = {}


def add(source, uid, name, email, created_date, status):
    users.setdefault(int(uid), {})[source] = dict(
        name=name, email=email, created_date=created_date, status=status
    )


for r in json.loads(Path("/data/source_a/users.json").read_bytes()):
    add("source_a", r["id"], r["full_name"], r["email"], r["registration_date"], r["status"])
with open("/data/source_b/users.csv", newline="") as f:
    for r in csv.DictReader(f):
        status = {"true": "active", "false": "inactive"}[r["is_active"]]
        add("source_b", r["user_id"], r["name"], r["email_address"], r["created_at"], status)
for r in pq.read_table("/data/source_c/users.parquet").to_pylist():
    status = "active" if r["active"] else "inactive"
    add("source_c", r["userId"], r["userName"], r["email"], r["joined"], status)

merged = pq.read_table("/app/merged_users.parquet").to_pylist()
if len(merged) != len(users) or {r["user_id"] for r in merged} != users.keys():
    raise SystemExit("Incorrect merged user IDs")
expected = []
for row in merged:
    uid = row["user_id"]
    if type(uid) is not int:
        raise SystemExit("Expected an integer user_id")
    records = users[uid]
    for field, selected in next(iter(records.values())).items():
        if row[field] != selected:
            raise SystemExit(f"Incorrect merged value: {uid} {field}")
        values = {source: record[field] for source, record in records.items()}
        if len(set(values.values())) > 1:
            expected.append(dict(user_id=uid, field=field, values=values, selected=selected))

report = json.loads(Path("/app/conflicts.json").read_bytes())
if report != {"total_conflicts": len(expected), "conflicts": expected}:
    raise SystemExit("Conflict report does not match source data")
PY
