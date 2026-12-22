#!/bin/bash
set -euo pipefail
cd /app

# The endpoint constraint couples the entire cable but has only three rows.
sed '/<size /i\  <option jacobian="dense" solver="PGS" tolerance="1e-14"/>' model_ref.xml > model.xml

python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
