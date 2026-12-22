#!/bin/bash
# Guest only: build the pinned source against the image's existing NumPy.
set -euo pipefail
cd /app
git clone --depth 1 --branch 0.5.3 https://github.com/SPOCKnots/pyknotid.git
cd pyknotid
bash /inputs/build-pyknotid.sh

# Run outside the checkout so the source tree cannot mask a broken installation.
cd /tmp
python3 -I -m pytest -v -p no:cacheprovider --junitxml=/tmp/verification.xml /inputs/test_outputs.py
python3 -I - <<'PY'
import json
from pathlib import Path
from xml.etree import ElementTree

import numpy as np
import pyknotid
import pyknotid.make as mk
from pyknotid.spacecurves import Knot

tests = ElementTree.parse("verification.xml").findall(".//testcase")
if len(tests) != 11 or any(test.find(tag) is not None for test in tests
                           for tag in ("failure", "error", "skipped")):
    raise RuntimeError("Expected all 11 verifier tests to pass without skips")
twist = Knot(mk.three_twist(num_points=100))
figure_eight = Knot(mk.figure_eight(num_points=100))
result = {
    "numpy": np.__version__,
    "pyknotid": pyknotid.__version__,
    "three_twist_alexander_at_minus_one": float(twist.alexander_polynomial(-1)),
    "figure_eight_determinant": int(figure_eight.determinant()),
    "passed": sorted(test.attrib["name"] for test in tests),
}
text = json.dumps(result, indent=2) + "\n"
Path("/app/pyknotid-result.json").write_text(text)
print(text)
PY
