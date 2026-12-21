#!/bin/bash
set -euo pipefail
cd /app
python3 -I - <<'PY'
import json
from pathlib import Path

import numpy as np
from scipy.optimize import curve_fit


def lorentzian(x, x0, gamma, amplitude, offset):
    return offset + amplitude / (1 + ((x - x0) / gamma) ** 2)


def fit(center, radius):
    window = np.abs(shift - center) < radius
    x, y = shift[window], intensity[window]
    initial = (x[y.argmax()], 15, np.ptp(y), y.min())
    params, _ = curve_fit(lorentzian, x, y, p0=initial)
    if params[1] <= 0 or params[2] <= 0:
        raise ValueError("expected a positive peak width and amplitude")
    return dict(zip(("x0", "gamma", "amplitude", "offset"), params.round(4).tolist()))


# Convert the decimal-comma wavelength column from nm to inverse cm.
lines = Path("graphene.dat").read_text().replace(",", ".").splitlines()
wavelength, intensity = np.loadtxt(lines, unpack=True)
shift = 1e7 / wavelength
peaks = {"G": fit(1580, 50), "2D": fit(2670, 150)}
Path("results.json").write_text(json.dumps(peaks, indent=2, allow_nan=False) + "\n")
print(peaks)
PY
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
