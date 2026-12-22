#!/bin/bash
set -euo pipefail
cd /app
python3 -I - <<'PY'
import json
import sqlite3
from pathlib import Path

page = Path("trunc.db").read_bytes()
if len(page) != 4096 or page[0] != 0x0D:
    raise ValueError("expected one SQLite table leaf page")

# The schema page was lost. Rebuild it in memory and let SQLite decode the leaf.
db = sqlite3.connect(":memory:")
db.execute("PRAGMA page_size = 4096")
db.execute("CREATE TABLE recovered(id INTEGER PRIMARY KEY, word TEXT, value NUMERIC)")
db.deserialize(db.serialize()[:len(page)] + page)
if db.execute("PRAGMA integrity_check").fetchall() != [("ok",)]:
    raise ValueError("invalid reconstructed database")
db.row_factory = sqlite3.Row
rows = [dict(row) for row in db.execute("SELECT word, value FROM recovered ORDER BY id")]
if not rows or len(rows) != int.from_bytes(page[3:5], "big"):
    raise ValueError("not all leaf cells were recovered")
Path("recover.json").write_text(json.dumps(rows, allow_nan=False) + "\n")
print("Recovered rows:", len(rows))
PY
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
