#!/bin/bash
set -eu

# Keep the controller out of interpreter-wide cleanup in the recorded shell.
exec -a pvisor-replay python3 -B "$(dirname "$0")/replay.py" "$@"
