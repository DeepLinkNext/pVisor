#!/bin/bash
# Guest only: build the pinned source against the image's existing NumPy.
set -euo pipefail
cd /app
git clone --depth 1 --branch 0.5.3 https://github.com/SPOCKnots/pyknotid.git
cd pyknotid
test "$(git rev-parse HEAD)" = 441c807dbec2ee32e1da572e24e58d52a4eb7afa
python3 -m pip install --quiet cython setuptools wheel pytest scipy

sed -i 's/^from fractions import gcd$/from math import gcd/' pyknotid/make/torus.py
find pyknotid \( -name '*.py' -o -name '*.pyx' \) -exec \
    sed -Ei 's/\b(np|n)\.(float|complex|int)\b/\2/g' {} +

# Planarity 1.1 nests layout coordinates separately for vertices and edges.
python3 - <<'PY'
from pathlib import Path

path = Path("pyknotid/representations/representation.py")
source = path.read_text()
original = "        g = planarity.networkx_graph(pg)"
assert source.count(original) == 1
path.write_text(source.replace(original, """        import networkx as nx
        g = nx.Graph(planarity.convert_from_pgraph(pg, to_type='networkx'))
        for kind, entries in [('vertex', g.nodes(data=True)), ('edge', g.edges(data=True))]:
            for *_, data in entries:
                layout = data[f'drawplanar_{kind}_info']
                data.update(pos=layout[f'{kind}_position'],
                            start=layout[f'{kind}_start'], end=layout[f'{kind}_end'])"""))
PY
python3 setup.py build_ext --inplace
python3 -m pip install --no-build-isolation .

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
