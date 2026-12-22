#!/bin/bash
set -euo pipefail
cd /app
cat > user.cpp <<'CPP'
#include "user.h"
#include <sstream>

void user_init() {
    // The custom libstdc++ retains numeric locale facets until process exit.
    // Initialize them before main.cpp switches new to the shorter-lived heap.
    std::ostringstream warmup;
    warmup << 1 << 1.0;
}

void user_main() {}
void user_cleanup() {}
CPP
# Memcheck does not require the remote debugging FIFOs.
VALGRIND_OPTS=--vgdb=no python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
