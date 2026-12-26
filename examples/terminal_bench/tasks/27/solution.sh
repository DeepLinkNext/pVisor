#!/bin/bash
set -euo pipefail
cd /app
python3 -I - <<'PY'
import numpy as np
from scipy.optimize import least_squares

size = 150_000
# Seven high-probability tokens bracket the desired entropy: log(6) < log(N)-10 < log(7).
counts = np.array([1, 6, size - 7])


def probabilities(params):
    peak, log_ratio = params
    tail = np.exp(-log_ratio) / size
    return np.array([peak, (1 - peak - counts[2] * tail) / 6, tail])


def errors(params):
    p = probabilities(params)
    log_ratio = np.log(size * p)
    return [(counts * p) @ log_ratio - 10, -counts @ log_ratio / size - 10]


fit = least_squares(errors, [0.25, 10], bounds=([1 / 7, 8], [0.5, 12]))
if not fit.success or np.max(np.abs(fit.fun)) > 1e-6:
    raise RuntimeError(fit.message)
np.save("dist.npy", np.repeat(probabilities(fit.x), counts), allow_pickle=False)
PY
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
