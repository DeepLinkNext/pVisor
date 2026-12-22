#!/bin/bash
set -euo pipefail
cd /app
cat > my_warrior.red <<'RED'
;redcode-94
;name Beacon
;strategy Scan backwards in pairs and clear towards the first mismatch.
;assert CORESIZE == 8000
        org scan
stride  dat.f #-8, #-8
ptr     dat.f 0,0
bomb    dat.f <2667, <5334
walk    add.f stride,scan
scan    seq.i -104,-100
        jmp found
        jmp walk
found   mov.ab scan,ptr
        add.ab #20,ptr
        spl #0
again   mov.i bomb,<ptr
        mov.i bomb,<ptr
        djn.f again,<-5
        end
RED
exec /usr/bin/python3 -I -m pytest -v -rP -p no:cacheprovider /inputs/test_outputs.py
