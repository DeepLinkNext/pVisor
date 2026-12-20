"""Linux KVM: check live validation, private data reuse and LOOKUP queue routing."""

import argparse
import collections
import json
import os
from pathlib import Path
import select
import shutil
import subprocess
import tempfile


def run(vm, probe, cpus, adaptive, private, grant):
    with tempfile.TemporaryDirectory() as directory, tempfile.TemporaryFile() as log:
        root = Path(directory)
        (root / "etc").mkdir()
        (root / "etc/hosts").write_text("127.0.0.1 localhost\n::1 localhost\n")
        shutil.copy2(probe, root / "probe")
        # The private guest creates file-0 and retains its writable descriptor.
        for i in range(1 if private else 0, 8):
            path = root / f"file-{i}"
            path.write_bytes(b"old")
            os.utime(path, (1, 1))
            if not private:
                subdir = root / f"dir-{i}"
                subdir.mkdir()
                (subdir / "item").write_bytes(b"x" * i)
        subject = root / "file-0"
        env = {k: v for k, v in os.environ.items() if not k.startswith(("PVISOR_VM_", "PVISOR_FS_"))}
        env.update(PVISOR_GUEST_KERNEL="rust-native", PVISOR_VM_FS_WORKERS="4",
                   PVISOR_RNGK_FS_TRACE="1", PVISOR_VM_FS_ADAPTIVE_METADATA=str(adaptive))
        env.pop("PVISOR_TEST_FS_DEVICE", None)
        if not grant:
            env["PVISOR_TEST_FS_DEVICE"] = "no-private-data"
        cmd = [vm, "--rootfs", root, "--cpus", str(cpus), "--memory", "256", "--task-stdio"]
        if private:
            cmd += ["--root-metadata-ttl-ms", "1"]
        cmd += ["--", "/probe", "--private-cache" if private else "--shared-cache"]
        with subprocess.Popen(cmd, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                              stderr=log) as proc:
            try:
                if not private:
                    for step in (b"restore-mtime", b"grow", b"shrink", b"replace"):
                        assert select.select([proc.stdout], [], [], 15)[0]
                        assert proc.stdout.readline() == step + b"\n"
                        if step == b"restore-mtime":
                            before = subject.stat()
                            subject.write_bytes(b"new")
                            os.utime(subject, (1, 1))
                            assert subject.stat().st_ctime_ns != before.st_ctime_ns
                        elif step == b"grow":
                            subject.write_bytes(b"newtail")
                        elif step == b"shrink":
                            os.truncate(subject, 2)
                        else:
                            subject.rename(root / "old")
                            subject.write_bytes(b"replacement")
                        proc.stdin.write(b"\n")
                        proc.stdin.flush()
                out, _ = proc.communicate(timeout=20)
                assert proc.returncode == 0 and out == b"CACHE_ROUTING_OK\n"
            except Exception:
                proc.kill()
                proc.wait()
                log.seek(0)
                print(log.read(400))
                raise
        assert subject.read_bytes() == (b"newtail" if private else b"replacement")
        log.seek(0)
        trace, = [json.loads(line.split(b" ", 1)[1]) for line in log
                  if line.startswith(b"rngk-fs-trace ")]
        assert trace["dropped"] == 0
        queues = collections.Counter(row[2] for row in trace["requests"] if row[1] == 3)
        lookups = collections.Counter(row[2] for row in trace["requests"] if row[1] == 1)
        print(f"{cpus=} {adaptive=} {private=} {grant=} GETATTR={dict(queues)} "
              f"LOOKUP={dict(lookups)}", flush=True)
        if private and grant:
            assert sum(queues.values()) < 64
        elif private:
            assert sum(queues.values()) >= 100
        else:
            assert sum(queues.values()) >= 256
            if cpus == 4:
                assert len(queues) == 4
                assert (max(lookups.values()) >= 240) == bool(adaptive)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    parser.add_argument("--guest", required=True, type=Path)
    args = parser.parse_args()
    for n in (1, 4):
        for adaptive in (0, 1):
            for private, grant in ((False, 1), (True, 0), (True, 1)):
                run(args.binary.resolve(), args.guest.resolve(), n, adaptive, private, grant)
