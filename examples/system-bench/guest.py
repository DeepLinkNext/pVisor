"""Run only in the offline Ubuntu guest. Never execute package scripts on the host."""

import json
import os
import re
import signal
import subprocess
import sys
import tempfile
import time
from pathlib import Path

CTEST = r"Test\s+#\d+: .+? Passed"
PATTERNS = {
    "zlib": r"\*\*\* zlib (?:(?:shared|64-bit) )?test OK \*\*\*",
    "cjson": CTEST,
    "fmt": CTEST,
    "xxhash": r"^--- PASS: ",
    "itoa": r"^test \S+ \.\.\. ok$",
    "junit": r"^OK \(([1-9]\d*) tests\)$",
    "nanoid": r"^# pass ([1-9]\d*)$",
    "sqlite": r"^0 errors out of ([1-9]\d*) tests",
    "git": r"^ok \d+ - ",
    "libuv": r"^ok 1 - \w+$",
    "redis": r"^15 tests, (15) passed, 0 failed$",
    "lua": r"^final OK !!!$",
}


def checks(name, output):
    pattern = re.compile(PATTERNS[name], re.MULTILINE)
    matches = pattern.findall(output)
    if name == "sqlite" and len(matches) != 3:
        return 0
    if name == "libuv" and len(set(matches)) != 11:
        return 0
    return sum(map(int, matches)) if pattern.groups else len(matches)


def stage(name, phase, argv, cwd):
    print(f"--- {name} {phase}", flush=True)
    start = time.monotonic()
    process = subprocess.Popen(
        argv,
        cwd=cwd,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    try:
        data, _ = process.communicate(timeout=1800)
        code = process.returncode
    except subprocess.TimeoutExpired:
        os.killpg(process.pid, signal.SIGKILL)
        data, _ = process.communicate(timeout=10)
        code = 124
    elapsed = round(time.monotonic() - start, 3)
    output = data.decode(errors="replace")
    print(output, flush=True)
    event = dict(suite=name, phase=phase, seconds=elapsed, exit=code)
    if re.search(r"^(?:.*: )?Segmentation fault\b", output, re.MULTILINE):
        event["signal_diagnostic"] = "Segmentation fault"
    if phase == "test":
        event["checks"] = checks(name, output)
    print("SYSTEM:" + json.dumps(event), flush=True)
    return not code and "signal_diagnostic" not in event and event.get("checks", 1) > 0


def main():
    os.environ.update(LC_ALL="C", TZ="UTC", CFLAGS="-O0")
    sources = json.loads(Path("/inputs/sources.json").read_bytes())
    failed = False
    for name in sys.argv[1:]:
        with tempfile.TemporaryDirectory(prefix=f"{name}-", dir="/tmp") as tmp:
            archive = "/inputs/" + name
            extract = ["unzip", "-q", archive] if name == "sqlite" else ["tar", "xf", archive]
            if "tests" in sources[name]:
                extract = ["bash", "-ec", 'tar xf "$1"; tar xf "$1-tests"', "--", archive]
            if not stage(name, "extract", extract, tmp):
                failed = True
                continue
            cwd = Path(tmp) / sources[name]["directory"]
            for phase in ("build", "test"):
                if not stage(name, phase, ["bash", "-e", f"/inputs/{name}.sh", phase], cwd):
                    failed = True
                    break
    return int(failed)


if __name__ == "__main__":
    raise SystemExit(main())
