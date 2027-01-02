"""Exercise a local Docker-compatible CLI and an image with Python 3, Bash and cat."""

import argparse
import fcntl
import os
import pty
import select
import struct
import subprocess
import termios
import time
import uuid
from contextlib import contextmanager


PROBE = """
import os, signal, sys

def size(*_):
    cols, rows = os.get_terminal_size()
    print(f'SIZE={rows}x{cols}', flush=True)

assert all(os.isatty(fd) for fd in (0, 1, 2))
assert os.tcgetpgrp(0) == os.getpgrp()
signal.signal(signal.SIGWINCH, size)
signal.signal(signal.SIGINT, lambda *_: sys.exit(130))
size()
lines = 0
for line in sys.stdin:
    if line == 'quit\\n':
        sys.exit(37)
    lines += 1
    print('GOT=' + line.strip(), flush=True)
    size()
    print(f'LINES={lines}', flush=True)
"""


def resize(fd, rows, columns):
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))


def acquire_terminal():
    os.setsid()
    fcntl.ioctl(0, termios.TIOCSCTTY, 0)


@contextmanager
def attached(command, initial, ready=None):
    master, slave = pty.openpty()
    process = None
    try:
        resize(master, *initial)
        original = termios.tcgetattr(slave)
        process = subprocess.Popen(
            command, stdin=slave, stdout=slave, stderr=slave, preexec_fn=acquire_terminal,
        )
        pending = bytearray()

        def expect(marker):
            deadline = time.monotonic() + 15
            while marker not in pending:
                remaining = deadline - time.monotonic()
                if remaining <= 0 or not select.select([master], [], [], min(remaining, 0.1))[0]:
                    if remaining <= 0 or process.poll() is not None:
                        raise AssertionError((command[:2], marker, bytes(pending)))
                    continue
                pending.extend(os.read(master, 4096))
            del pending[:pending.index(marker) + len(marker)]

        def finish(keys, code):
            os.write(master, keys)
            actual = process.wait(timeout=15)
            assert actual == code, (command[:2], actual, code)
            assert termios.tcgetattr(slave) == original, "host terminal was not restored"

        expect(ready or b"SIZE=%dx%d\r\n" % initial)
        assert not termios.tcgetattr(slave)[3] & (termios.ICANON | termios.ECHO | termios.ISIG)
        yield master, expect, finish
    finally:
        if process is not None and process.poll() is None:
            process.kill()
            process.wait(timeout=5)
        os.close(slave)
        os.close(master)


def check(cli, image):
    name = "pty-" + uuid.uuid4().hex
    program = ["/usr/bin/python3", "-B", "-c", PROBE]
    run = [cli, "run", "--rm", "--network", "none", "--name", name, "-it"]
    shell = ["-e", "PS1=ready> ", "-e", "TERM=dumb"]
    bash = ["/bin/bash", "--noprofile", "--norc", "-i"]
    try:
        with attached([*run, image, *program], (27, 83)) as (main, output, finish):
            resize(main, 41, 111)
            output(b"SIZE=41x111\r\n")
            for keys, code in [(b"\x03", 130), (b"quit\r", 37)]:
                with attached([cli, "exec", "-it", name, *program], (29, 90)) as exec_pty:
                    fd, expect, stop = exec_pty
                    resize(fd, 33, 99)
                    expect(b"SIZE=33x99\r\n")
                    os.write(fd, b"exec\r")
                    expect(b"GOT=exec\r\n")
                    stop(keys, code)
                os.write(main, b"main\r")
                output(b"GOT=main\r\nSIZE=41x111\r\n")
            check_shell([cli, "exec", "-it", *shell, name, *bash])
            resize(main, 27, 83)
            output(b"SIZE=27x83\r\n")
            finish(b"quit\r", 37)
        with attached([*run, image, *program], (24, 80)) as (_, _, finish):
            finish(b"\x03", 130)
        check_shell([*run, *shell, image, *bash])
        with attached([*run, image, *program], (24, 80)) as (fd, expect, finish):
            os.write(fd, b"first\r")
            expect(b"LINES=1\r\n")
            os.write(fd, b"\x10")
            time.sleep(0.1)
            finish(b"\x11", 0)
        reconnect = [cli, "container", "attach", "--detach-keys=ctrl-b,ctrl-d", name]
        with attached(reconnect, (31, 90)) as (fd, expect, finish):
            os.write(fd, b"second\r")
            expect(b"LINES=2\r\n")
            finish(b"\x02\x04", 1)
        with attached([cli, "attach", name], (32, 92)) as (fd, expect, finish):
            os.write(fd, b"third\r")
            expect(b"LINES=3\r\n")
            finish(b"quit\r", 37)
        check_background_input(cli, image, name)
    finally:
        subprocess.run([cli, "rm", "-f", name], capture_output=True, timeout=15)


def check_background_input(cli, image, name):
    subprocess.run(
        [cli, "run", "-di", "--name", name, "--network", "none", image, "cat"],
        check=True, timeout=15, capture_output=True,
    )
    for marker in [b"first\x10\x11\n", b"second\n"]:
        with subprocess.Popen(
            [cli, "attach", name], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        ) as client:
            try:
                client.stdin.write(marker)
                client.stdin.close()
                assert select.select([client.stdout], [], [], 10)[0]
                assert client.stdout.readline() == marker
                try:
                    client.wait(timeout=0.3)
                except subprocess.TimeoutExpired:
                    pass
                else:
                    raise AssertionError("attach stopped following after pipe EOF")
            finally:
                client.kill()
                client.wait(timeout=5)


def check_shell(command):
    with attached(command, (24, 80), b"ready> ") as (fd, expect, finish):
        os.write(fd, b"cat\r")
        expect(b"cat\r\n")
        os.write(fd, b"one\r")
        expect(b"one\r\none\r\n")
        os.write(fd, b"\x03")
        expect(b"ready> ")
        os.write(fd, b"echo code=$?\r")
        expect(b"\r\ncode=130\r\nready> ")
        finish(b"\x04", 0)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cli")
    parser.add_argument("image")
    args = parser.parse_args()
    check(args.cli, args.image)
    print("CONTAINER_PTY_OK")
