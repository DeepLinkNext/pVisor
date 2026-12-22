#!/bin/bash
set -euo pipefail
cd /app
mkdir povray-2.2
for archive in /opt/POV{SRC,DOC}.TAR.Z; do
    gzip -dc "$archive" | tar xf - -C povray-2.2
done
(
    cd povray-2.2/source
    cp ../machine/unix/unix.c .
    # Use libc declarations instead of the 1994 header's int-sized malloc.
    sed '/^char \*getenv PARAMS/,$d' ../machine/unix/unixconf.h > config.h
    gcc -std=gnu89 -fcommon -O2 -include stdlib.h -include time.h \
        -o /usr/local/bin/povray ./*.c -lm
)
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
