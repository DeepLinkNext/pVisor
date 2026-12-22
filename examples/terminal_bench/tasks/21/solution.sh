#!/bin/bash
set -euo pipefail

cd /opt
sha256sum -c CompCert.sha256
mkdir /tmp/CompCert
tar -xzf CompCert.tar.gz --strip-components=1 -C /tmp/CompCert
cd /tmp/CompCert
test ! -e ccomp
test "$(uname -s -m)" = "Linux x86_64"
./configure -use-external-Flocq -use-external-MenhirLib x86_64-linux
make depend
make -j2 all
make install

cd /app
mkdir /tests
cp /inputs/{positive,negative}_probe.c /tests/
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
