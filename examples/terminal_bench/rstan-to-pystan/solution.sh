#!/bin/bash
set -euo pipefail
cd /app
export PATH="/opt/stan/bin:$PATH" CC=clang CXX=clang++ OPENBLAS_NUM_THREADS=1
cp /inputs/pystan_analysis.py /app/pystan_analysis.py
python3 -I pystan_analysis.py
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
