#!/bin/bash
set -euo pipefail
cd /app
cat > eigen.py <<'PY'
from numpy import hypot
from scipy.linalg.lapack import dgeev


def find_dominant_eigenvalue_and_eigenvector(A):
    real, imag, _, vectors, info = dgeev(A, compute_vl=False)
    if info:
        raise ArithmeticError(f"LAPACK dgeev failed: {info}")
    # LAPACK stores conjugate pairs with the positive member first;
    # argmax chooses that column when the magnitudes tie.
    i = hypot(real, imag).argmax()
    if imag[i] == 0:
        return real[i], vectors[:, i]
    return complex(real[i], imag[i]), vectors[:, i] + 1j * vectors[:, i + 1]
PY
python3 -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
