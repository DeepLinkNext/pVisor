#!/bin/bash
set -euo pipefail
cd /app
dpkg-source -x pmars_*.dsc
# Omit X11 without enabling SERVER, which would also remove the debugger.
make -C pmars-0.9.4/src CFLAGS="-O2 -DEXT94 -DPERMUTATE -DRWLIMIT" LIB=
install -m 755 pmars-0.9.4/src/pmars /usr/local/bin/pmars
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
