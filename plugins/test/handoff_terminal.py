"""Run the documented Codex handoff in a terminal and confirm only the expected discard."""

import os
import select
import signal
import subprocess
import sys
import time


def handoff(script):
    master, slave = os.openpty()
    try:
        with subprocess.Popen(
            ["sh", "-eu", "-c", script],
            stdin=slave,
            stdout=slave,
            stderr=slave,
            start_new_session=True,
        ) as child:
            deadline = time.monotonic() + 25
            output = bytearray()
            try:
                while b"[y/N]" not in output:
                    if time.monotonic() >= deadline or len(output) > 65536:
                        raise RuntimeError("discard prompt exceeded time or output limit")
                    if select.select([master], [], [], 0.2)[0]:
                        output.extend(os.read(master, 4096))
                    elif child.poll() is not None:
                        raise RuntimeError("handoff exited before the discard prompt")
                _, marker, preview = output.rpartition(b"Discard preview")
                if (
                    not marker
                    or b"1 project change; 0 environment; 0 unclassified" not in preview
                    or b"Added discarded.txt" not in preview
                    or b"accepted.txt" in preview
                ):
                    raise RuntimeError("unexpected discard inventory")
                os.write(master, b"y\n")
                if child.wait(timeout=max(0, deadline - time.monotonic())) != 0:
                    raise RuntimeError("documented discard failed")
            finally:
                if child.poll() is None:
                    os.killpg(child.pid, signal.SIGKILL)
                sys.stdout.buffer.write(output)
    finally:
        os.close(master)
        os.close(slave)


if __name__ == "__main__":
    handoff(sys.argv[1])
