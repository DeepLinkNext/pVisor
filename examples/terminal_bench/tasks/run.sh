#!/usr/bin/env bash
set -euo pipefail
task=$(cd "$(dirname "$0")" && pwd)
backend=$(basename "$0" .sh)
if [[ "$backend" == run ]]; then backend=all; fi
exec python3 -Bu "$task/../../run.py" "$task" "$backend" "$@"
