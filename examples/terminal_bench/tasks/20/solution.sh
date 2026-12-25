#!/bin/bash
set -euo pipefail
cd /app
python3 -I - <<'PY'
from hashlib import sha256
from pathlib import Path

image_digest = sha256(Path("code.png").read_bytes()).digest()
result = sha256(image_digest + image_digest[:10] + b"0000TBENCH-SALT")
Path("output.txt").write_text(result.hexdigest() + "\n")
PY
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
