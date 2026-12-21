#!/bin/bash
set -euo pipefail
cd /app
python3 -I /inputs/generate.py
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
