#!/bin/bash
set -euo pipefail
cd /app
mkdir -p vectorops index/simple/vectorops
cp /inputs/candidate-0.py.txt vectorops/__init__.py
cp /inputs/candidate-1.py.txt setup.py
export SOURCE_DATE_EPOCH=1704067200 PIP_DISABLE_PIP_VERSION_CHECK=1 PIP_NO_CACHE_DIR=1
python3 -m pip wheel --no-deps --no-index --no-build-isolation -w index/simple/vectorops .
python3 -I -m http.server 8080 --bind 127.0.0.1 --directory /app/index >/tmp/index.log 2>&1 &
server=$!
trap 'kill "$server" 2>/dev/null || true; wait "$server" || true' EXIT
cd /tmp
curl --silent --show-error --fail --retry-connrefused --retry 4 --max-time 5 \
    http://localhost:8080/simple/vectorops/ | grep 'vectorops-0.1.0-py3-none-any.whl'
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
python3 -I - <<'PY'
from importlib.metadata import version
from pathlib import Path
import sysconfig
import vectorops

assert version("vectorops") == "0.1.0"
assert Path(vectorops.__file__).resolve().is_relative_to(sysconfig.get_path("purelib"))
assert vectorops.dotproduct([1, 1], [0, 1]) == 1
PY
