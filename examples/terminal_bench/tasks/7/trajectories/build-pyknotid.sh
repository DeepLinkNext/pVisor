#!/bin/bash
set -euo pipefail
cd /app/pyknotid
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
cd /tmp
python3 -I - <<'PY'
import numpy
import pyknotid.make as mk
from pyknotid import cinvariants
from pyknotid.spacecurves import Knot, ccomplexity, chelpers

assert numpy.__version__ == "2.3.0"
assert all(m.__file__.endswith(".so") for m in (chelpers, ccomplexity, cinvariants))
result = Knot(mk.three_twist(num_points=100)).alexander_polynomial(-1)
assert abs(result - 7) < 1e-6
print("NumPy", numpy.__version__, "three native extensions loaded; Alexander(-1):", result)
PY
