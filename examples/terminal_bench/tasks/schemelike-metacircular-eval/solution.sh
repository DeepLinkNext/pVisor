#!/bin/bash
set -euo pipefail
cd /app
cp /inputs/eval.scm .

# The image contains the public suite only. The verifier discovers both directories.
python3 -I - <<'PY'
import hashlib
import json
from pathlib import Path

public = Path("test").resolve()
files = {p.name: p.read_text() for p in sorted(public.glob("*.scm"))}
digest = hashlib.sha256((json.dumps(files, indent=2) + "\n").encode()).hexdigest()
if digest != "ba976bcb8218ce3c0b2a1ac2d69505786fe94066d7bdc2880705ed04997afadf":
    raise SystemExit("Unexpected public Scheme suite")

shadow = Path("/tests/shadow_test")
shadow.mkdir(parents=True)
shadow.with_name("test").symlink_to(public, target_is_directory=True)
for name, source in json.loads(Path("/inputs/shadow_test.json").read_text()).items():
    if Path(name).name != name or not name.endswith(".scm"):
        raise ValueError(name)
    (shadow / name).write_text(source)
PY

python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
