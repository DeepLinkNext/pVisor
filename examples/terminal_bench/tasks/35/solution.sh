#!/usr/bin/env bash
set -euo pipefail
cd /app
cat > headless_terminal.py <<'PY'
import subprocess
import time
import uuid
import weakref

from base_terminal import BaseTerminal


class HeadlessTerminal(BaseTerminal):
    def __init__(self):
        self.tmux = ["tmux", "-S", f"/tmp/{uuid.uuid4().hex}.sock"]
        self._run("new-session", "-d", "-s", "shell", "/bin/bash", "-i")
        weakref.finalize(self, subprocess.run, [*self.tmux, "kill-server"], timeout=5)

    def _run(self, *args, data=None):
        subprocess.run([*self.tmux, *args], input=data, check=True, timeout=10)

    def send_keystrokes(self, keystrokes: str, wait_sec: float = 0.0) -> None:
        if keystrokes:
            self._run("load-buffer", "-", data=keystrokes.encode())
            self._run("paste-buffer", "-d", "-t", "shell")
        time.sleep(wait_sec)
PY
python3 -I -m pytest -v -p no:cacheprovider /inputs/test_outputs.py
