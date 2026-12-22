#!/bin/bash
set -euo pipefail
cd /app
python3 -I - <<'PY'
from functools import cache
from itertools import combinations, permutations

import numpy as np
import pandas as pd

data = pd.read_csv("bn_sample_10k.csv")
nodes = sorted(set(data.columns) - {"U"}, reverse=True)


@cache
def fit(node, parents):
    design = np.column_stack([np.ones(len(data)), *(data[p] for p in parents)])
    y = data[node].to_numpy()
    coefficients = np.linalg.lstsq(design, y, rcond=None)[0]
    return coefficients, np.std(y - design @ coefficients)


# All candidates have six edges, so maximizing Gaussian likelihood only
# requires minimizing the sum of log residual standard deviations.
best = np.inf
for perm in permutations(nodes):
    order = ("U", *perm)
    for edges in combinations(combinations(order, 2), 6):
        parents = {v: tuple(sorted(u for u, w in edges if w == v)) for v in order}
        score = sum(np.log(fit(v, parents[v])[1]) for v in order)
        # Descending permutations put alphabetically later parents first on ties.
        if score < best - 1e-10:
            best, learned, topology = score, parents, order


def save_edges(filename, graph):
    edges = sorted((v, u) for v in graph for u in graph[v])
    pd.DataFrame(edges, columns=["to", "from"]).to_csv(filename, index=False)
    print(filename, edges)


save_edges("learned_dag.csv", learned)
intervened = dict(learned, Y=())
save_edges("intervened_dag.csv", intervened)

rng = np.random.default_rng(42)
sample = {}
for node in topology:
    if node == "Y":
        sample[node] = np.zeros(10_000)
        continue
    parents = intervened[node]
    coefficients, sigma = fit(node, parents)
    mean = coefficients[0] + sum(b * sample[p] for b, p in zip(coefficients[1:], parents))
    sample[node] = mean + rng.normal(0, sigma, 10_000)

result = pd.DataFrame(sample, columns=data.columns)
assert result.shape == (10_000, 5) and np.isfinite(result.values).all()
assert (result["Y"] == 0).all()
result.to_csv("final_bn_sample.csv", index=False, float_format="%.10f")
print(result.agg(["mean", "std"]))
PY
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
