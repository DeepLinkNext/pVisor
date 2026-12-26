#!/bin/bash
set -euo pipefail
cd /app/ocaml

src=runtime/shared_heap.c
echo "61736bcbab5cfbc4d4f708d5fd09975e89ba4f303b364d16fcde23e873fc56a6  $src" | sha256sum -c -
cp "$src" /tmp/shared_heap.c.orig
# The run length already accounts for trailing free slots. Advance one pool slot.
sed -i 's/^      p += Whsize_hd(hd);$/      p += wh;/' "$src"
if diff -u --label "a/$src" --label "b/$src" /tmp/shared_heap.c.orig "$src" > /tmp/full_patch.patch; then
    echo "No change to pool_sweep" >&2
    exit 1
else
    test "$?" -eq 1
fi

./configure
make -j2
rm -f tests.txt
make -C testsuite one DIR=tests/basic | tee tests.txt
/usr/bin/python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
