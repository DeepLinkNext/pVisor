"""Run only inside the isolated SWE-bench container."""

import hashlib
import json
import os
import signal
import subprocess
import tempfile
import time


def execute(argv, limit):
    start = time.monotonic()
    with tempfile.TemporaryFile() as output:
        process = subprocess.Popen(
            argv,
            cwd="/testbed",
            stdin=subprocess.DEVNULL,
            stdout=output,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        try:
            code = process.wait(timeout=limit)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=5)
            raise
        seconds = round(time.monotonic() - start, 6)
        output.seek(0)
        digest = hashlib.sha256()
        for block in iter(lambda: output.read(65536), b""):
            digest.update(block)
        output.seek(0)
        return dict(
            exit=code,
            seconds=seconds,
            sha256=digest.hexdigest(),
            preview=output.read(2048).decode(errors="replace"),
        )


def main():
    with open("/inputs/replay.json") as stream:
        replay = json.load(stream)
    env = replay["environment"]
    os.environ.update(env["env"])
    for call in replay["actions"] + [replay["submit"]]:
        result = execute(["/bin/bash", "-c", call["command"]], env["timeout"])
        print("SWE:" + json.dumps(dict(result, id=call["id"])), flush=True)
    diff = execute(["git", "diff", "--binary", "HEAD", "--"], env["timeout"])
    print("SWE:" + json.dumps(dict(diff, id="git-diff")), flush=True)


if __name__ == "__main__":
    main()
