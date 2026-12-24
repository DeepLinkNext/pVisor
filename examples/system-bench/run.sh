#!/usr/bin/env bash
set -euo pipefail
exec python3 -Bu "$(dirname "$0")/run.py" "$@"
