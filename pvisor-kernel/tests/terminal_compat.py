"""Run in a disposable Linux guest with only lo, tmux and util-linux script."""

import ctypes
import errno
import os
import select
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path


class TerminalCompatibility(unittest.TestCase):
    def test_first_unprivileged_write_to_image_directory(self):
        # Run before tmux or any root process creates a file in /tmp.
        result = subprocess.run(
            [sys.executable, "-c", """
import os, stat, tempfile
os.setgroups([])
os.setgid(65534)
os.setuid(65534)
with tempfile.NamedTemporaryFile(dir="/tmp") as f:
    assert os.stat(f.name).st_uid == 65534
    for target in ("/tmp", f.name):
        try:
            os.chown(target, 1234, -1)
        except PermissionError:
            pass
        else:
            raise AssertionError("unprivileged chown succeeded")
st = os.stat("/tmp")
assert (st.st_uid, st.st_gid, stat.S_IMODE(st.st_mode)) == (0, 0, 0o1777)
"""],
            capture_output=True, text=True, timeout=4,
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_unprivileged_ephemeral_ports(self):
        result = subprocess.run(
            [sys.executable, "-c", """
import os, socket
os.setgroups([])
os.setgid(65534)
os.setuid(65534)
for kind in (socket.SOCK_DGRAM, socket.SOCK_STREAM):
    with socket.socket(type=kind) as s:
        s.bind(("127.0.0.1", 0))
        assert s.getsockname()[1] >= 1024
"""],
            capture_output=True, text=True, timeout=4,
        )
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_wildcard_listener(self):
        with socket.socket() as listener:
            listener.bind(("0.0.0.0", 0))
            port = listener.getsockname()[1]
            self.assertGreater(port, 0)
            listener.listen(4)
            listener.settimeout(2)
            self.assertEqual(listener.getsockname(), ("0.0.0.0", port))
            for _ in range(2):
                with socket.socket() as client:
                    client.settimeout(2)
                    client.bind(("0.0.0.0", 0))
                    client.connect(("127.0.0.1", port))
                    with listener.accept()[0] as peer:
                        peer.settimeout(2)
                        self.assertEqual(peer.getsockname(), ("127.0.0.1", port))
                        self.assertEqual(client.getsockname(), peer.getpeername())
                        client.sendall(b"request")
                        self.assertEqual(peer.recv(7, socket.MSG_WAITALL), b"request")
                        peer.sendall(b"ok")
                        self.assertEqual(client.recv(2, socket.MSG_WAITALL), b"ok")

    def test_bind_conflicts(self):
        for first, second in [("0.0.0.0", "127.0.0.1"), ("127.0.0.1", "0.0.0.0")]:
            with self.subTest(first=first), socket.socket() as a, socket.socket() as b:
                a.bind((first, 0))
                port = a.getsockname()[1]
                with self.assertRaises(OSError) as error:
                    b.bind((second, port))
                self.assertEqual(error.exception.errno, errno.EADDRINUSE)
                a.close()
                b.bind((second, port))
        with socket.socket() as s:
            with self.assertRaises(OSError) as error:
                s.bind(("192.0.2.1", 0))
            self.assertEqual(error.exception.errno, errno.EADDRNOTAVAIL)

    def test_listener_conflicts_even_with_reuse(self):
        for first, second in [("0.0.0.0", "127.0.0.1"), ("127.0.0.1", "0.0.0.0")]:
            with self.subTest(first=first), socket.socket() as a, socket.socket() as b:
                for s in (a, b):
                    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                a.bind((first, 0))
                b.bind((second, a.getsockname()[1]))
                a.listen()
                with self.assertRaises(OSError) as error:
                    b.listen()
                self.assertEqual(error.exception.errno, errno.EADDRINUSE)

    def test_child_signal_matches_waitid(self):
        old = signal.pthread_sigmask(signal.SIG_BLOCK, {signal.SIGCHLD})
        self.addCleanup(signal.pthread_sigmask, signal.SIG_SETMASK, old)
        libc = ctypes.CDLL(None, use_errno=True)
        mask = (ctypes.c_ulong * 16)()
        mask[0] = 1 << (signal.SIGCHLD - 1)
        fd = libc.signalfd(-1, ctypes.byref(mask), os.O_NONBLOCK | os.O_CLOEXEC)
        self.assertGreaterEqual(fd, 0, ctypes.get_errno())
        self.addCleanup(os.close, fd)
        for code, status in [(os.CLD_EXITED, 7), (os.CLD_KILLED, signal.SIGKILL)]:
            pid = os.fork()
            if not pid:
                if code == os.CLD_KILLED:
                    os.kill(os.getpid(), status)
                os._exit(status)
            try:
                self.assertTrue(select.select([fd], [], [], 2)[0])
                data = os.read(fd, 128)
                self.assertEqual(len(data), 128)
                info = struct.unpack_from("=IiiII20xi", data)
                self.assertEqual(info, (signal.SIGCHLD, 0, code, pid, os.getuid(), status))
                event = os.waitid(os.P_PID, pid, os.WEXITED | os.WNOWAIT)
                self.assertEqual((event.si_pid, event.si_code, event.si_status), (pid, code, status))
            finally:
                os.waitpid(pid, 0)

    def test_shell_handoff(self):
        with tempfile.TemporaryDirectory() as tmp:
            def tmux(*args, check=True):
                return subprocess.run(
                    ["tmux", "-S", str(Path(tmp) / "pty.sock"), *args],
                    env={**os.environ, "SHELL": "/bin/bash"},
                    capture_output=True, text=True, timeout=3, check=check,
                ).stdout

            def expect(suffix):
                deadline = time.monotonic() + 3
                while True:
                    text = tmux("capture-pane", "-p", "-t", "test").rstrip()
                    if text.endswith(suffix):
                        return
                    if time.monotonic() > deadline:
                        self.fail(text)
                    time.sleep(0.05)

            try:
                tmux("-f", "/dev/null", "new-session", "-d", "-s", "test",
                     "script -q -c \"env PS1=inner: /bin/bash --noprofile --norc -i\" /dev/null; "
                     "PS1=outer: exec /bin/bash --noprofile --norc -i")
                expect("inner:")
                tmux("send-keys", "-t", "test", "exit 7", "Enter")
                expect("outer:")
                tmux("send-keys", "-t", "test", "echo ACTIVE", "Enter")
                expect("\nACTIVE\nouter:")
            finally:
                tmux("kill-server", check=False)


if __name__ == "__main__":
    unittest.main()
