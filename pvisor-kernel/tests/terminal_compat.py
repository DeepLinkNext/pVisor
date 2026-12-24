"""Run in a disposable Linux guest with only lo, tmux and util-linux script."""

import ctypes
import errno
import fcntl
import os
import select
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time
import unittest
from pathlib import Path


class TerminalCompatibility(unittest.TestCase):
    @unittest.skipUnless(os.uname().machine == "x86_64", "x86-64 initial stack layout")
    def test_exec_stack_subpage_randomization(self):
        probe = """
import ctypes, os, sys
getauxval = ctypes.CDLL(None).getauxval
getauxval.restype = ctypes.c_ulong
random_data = getauxval(25)  # AT_RANDOM
assert random_data and sys.argv[1:] == ['argument']
assert os.environ['STACK_TEST'] == 'environment'
print(random_data % os.sysconf('SC_PAGE_SIZE'))
"""
        offsets = {
            subprocess.check_output(
                [sys.executable, "-c", probe, "argument"],
                env={**os.environ, "STACK_TEST": "environment"}, timeout=3,
            )
            for _ in range(8)
        }
        self.assertGreater(len(offsets), 1)

    def test_unprivileged_traceme_exec(self):
        # Run both sides without CAP_SYS_PTRACE so relational Yama checks ancestry.
        subprocess.run([sys.executable, "-c", """
import ctypes, os, signal

ptrace = ctypes.CDLL(None, use_errno=True).ptrace
PTRACE_TRACEME, PTRACE_CONT = 0, 7
pid = os.fork()
if pid == 0:
    if ptrace(PTRACE_TRACEME, 0, 0, 0) != 0:
        os._exit(ctypes.get_errno())
    os.execl("/bin/true", "true")

_, status = os.waitpid(pid, 0)
assert os.WIFSTOPPED(status) and os.WSTOPSIG(status) == signal.SIGTRAP, status
assert ptrace(PTRACE_CONT, pid, 0, 0) == 0, ctypes.get_errno()
_, status = os.waitpid(pid, 0)
assert os.waitstatus_to_exitcode(status) == 0, status
"""], user=65534, group=65534, extra_groups=[], timeout=5, check=True)

    def test_getcwd_after_directory_removal(self):
        with tempfile.TemporaryDirectory() as tmp:
            original = os.getcwd()
            cwd = Path(tmp, "cwd")
            cwd.mkdir()
            os.chdir(cwd)
            try:
                self.assertEqual(os.getcwd(), str(cwd))
                # A separate process removes the shell's working directory in #72.
                subprocess.run(["rmdir", str(cwd)], check=True, timeout=3)
                with self.assertRaises(FileNotFoundError):
                    os.getcwd()
                cwd.mkdir()
                with self.assertRaises(FileNotFoundError):
                    os.getcwd()
                os.chdir(cwd)
                self.assertEqual(os.getcwd(), str(cwd))
            finally:
                os.chdir(original)

    def test_getcwd_after_directory_rename(self):
        for cross_parent in (False, True):
            with self.subTest(cross_parent=cross_parent), tempfile.TemporaryDirectory() as tmp:
                original = os.getcwd()
                source = Path(tmp, "source")
                destination = Path(tmp, "other" if cross_parent else ".", "destination")
                source.mkdir()
                destination.mkdir(parents=True)
                os.chdir(destination)
                try:
                    os.replace(source, destination)
                    with self.assertRaises(FileNotFoundError):
                        os.getcwd()
                    os.chdir(destination)
                    destination.rename(source)
                    self.assertEqual(os.getcwd(), str(source))
                    (source / "child").mkdir()
                    with self.assertRaises(OSError) as error:
                        source.rmdir()
                    self.assertEqual(error.exception.errno, errno.ENOTEMPTY)
                    self.assertEqual(os.getcwd(), str(source))
                finally:
                    os.chdir(original)

    def test_receive_dontwait_is_per_call(self):
        def check(sock):
            self.assertTrue(os.get_blocking(sock.fileno()))
            with self.assertRaises(BlockingIOError) as error:
                sock.recv(64, socket.MSG_DONTWAIT)
            self.assertEqual(error.exception.errno, errno.EAGAIN)
            self.assertTrue(os.get_blocking(sock.fileno()))

        def timeout(*_):
            self.fail("MSG_DONTWAIT receive blocked")

        old = signal.signal(signal.SIGALRM, timeout)
        try:
            signal.alarm(3)
            with socket.socket(socket.AF_NETLINK, socket.SOCK_RAW, socket.NETLINK_ROUTE) as route:
                route.bind((0, 0))
                check(route)
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as udp:
                udp.bind(("127.0.0.1", 0))
                check(udp)
            for kind in (socket.SOCK_STREAM, socket.SOCK_DGRAM, socket.SOCK_SEQPACKET):
                a, b = socket.socketpair(type=kind)
                with self.subTest(kind=kind), a, b:
                    check(a)
                    b.sendall(b"ok")
                    self.assertEqual(a.recv(2, socket.MSG_DONTWAIT | socket.MSG_PEEK), b"ok")
                    self.assertEqual(a.recv(2), b"ok")
        finally:
            signal.alarm(0)
            signal.signal(signal.SIGALRM, old)

    def test_task_links_follow_live_threads(self):
        task = Path("/proc/self/task")
        ready, release = threading.Event(), threading.Event()

        def worker():
            ready.set()
            release.wait(5)

        before = task.stat().st_nlink
        self.assertEqual(before, 2 + len(list(task.iterdir())))
        thread = threading.Thread(target=worker)
        thread.start()
        try:
            self.assertTrue(ready.wait(2))
            self.assertEqual(task.stat().st_nlink, before + 1)
        finally:
            release.set()
            thread.join(2)
        deadline = time.monotonic() + 2
        while task.stat().st_nlink != before and time.monotonic() < deadline:
            time.sleep(0.01)
        self.assertEqual(task.stat().st_nlink, before)

    def test_unix_socket_identity(self):
        for kind in (socket.SOCK_STREAM, socket.SOCK_SEQPACKET, socket.SOCK_DGRAM):
            with self.subTest(kind=kind), socket.socket(socket.AF_UNIX, kind) as endpoint:
                self.assertEqual(endpoint.getsockopt(socket.SOL_SOCKET, socket.SO_DOMAIN), socket.AF_UNIX)
                self.assertEqual(endpoint.getsockopt(socket.SOL_SOCKET, socket.SO_PROTOCOL), 0)

    @unittest.skipUnless(os.getenv("RNGK_RIGHTS_TEST") == "1", "RNGK without CAP_SYS_ADMIN")
    def test_unix_rights_cycle_guard(self):
        def reject(sender, *files):
            with self.assertRaises(OSError) as error:
                socket.send_fds(sender, [b"x"], [file.fileno() for file in files])
            self.assertEqual(error.exception.errno, errno.EPERM)

        def receive(receiver, flags=0):
            data, ancillary, _, _ = receiver.recvmsg(1, socket.CMSG_SPACE(4), flags)
            self.assertEqual(data, b"x")
            self.assertEqual(len(ancillary), 1)
            level, kind, payload = ancillary[0]
            self.assertEqual((level, kind), (socket.SOL_SOCKET, socket.SCM_RIGHTS))
            os.close(struct.unpack("i", payload)[0])

        for kind in (socket.SOCK_STREAM, socket.SOCK_SEQPACKET):
            a, b = socket.socketpair(type=kind)
            c, d = socket.socketpair(type=kind)
            with self.subTest(kind=kind), a, b, c, d:
                for endpoint in (a, b, c, d):
                    endpoint.settimeout(2)
                reject(a, a)
                reject(a, b)
                reject(a, c, b)
                socket.send_fds(a, [b"x"], [c.fileno()])
                reject(d, b)
                receive(b, socket.MSG_PEEK)
                reject(c, a)
                receive(b)
                socket.send_fds(c, [b"x"], [a.fileno()])
                receive(d)

    def test_unix_socket_handoff(self):
        for kind in (socket.SOCK_STREAM, socket.SOCK_SEQPACKET):
            sender, receiver = socket.socketpair(type=kind)
            endpoint, peer = socket.socketpair()
            with self.subTest(kind=kind), sender, receiver, endpoint, peer:
                peer.settimeout(2)
                receiver.settimeout(2)
                self.assertEqual(socket.send_fds(sender, [b"x"], [endpoint.fileno()]), 1)
                endpoint.close()
                data, fds, _, _ = socket.recv_fds(receiver, 1, 1)
                self.assertEqual(data, b"x")
                self.assertEqual(len(fds), 1)
                with socket.socket(fileno=fds[0]) as received:
                    received.sendall(b"ok")
                    self.assertEqual(peer.recv(2), b"ok")
                self.assertEqual(peer.recv(1), b"")

    def test_poll_duplicate_endpoint_keeps_read_interest(self):
        class PollFD(ctypes.Structure):
            _fields_ = [("fd", ctypes.c_int), ("events", ctypes.c_short),
                        ("revents", ctypes.c_short)]

        poll = ctypes.CDLL(None, use_errno=True).poll
        for duplicate in (False, True):
            with self.subTest(duplicate=duplicate):
                reader, writer = socket.socketpair()
                with reader, writer, reader.dup() as alias:
                    fd = alias.fileno() if duplicate else reader.fileno()
                    entries = (PollFD * 2)(PollFD(reader.fileno(), select.POLLIN), PollFD(fd, 0))
                    send = threading.Timer(0.05, writer.sendall, args=(b"x",))
                    send.start()
                    try:
                        self.assertEqual(poll(entries, 2, 1000), 1)
                        self.assertEqual([p.revents for p in entries], [select.POLLIN, 0])
                    finally:
                        send.join()

    def test_last_master_close_signals_controlling_session(self):
        master, slave = os.openpty()
        duplicate = os.dup(master)
        ready, notify = os.pipe()
        child = os.fork()
        if not child:
            os.close(ready)
            os.close(master)
            os.close(duplicate)
            os.setsid()
            fcntl.ioctl(slave, termios.TIOCSCTTY, 0)
            signal.signal(signal.SIGHUP, signal.SIG_DFL)
            signal.alarm(4)
            os.write(notify, b"!")
            signal.pause()
            os._exit(1)
        os.close(notify)
        os.close(slave)
        try:
            self.assertTrue(select.select([ready], [], [], 2)[0])
            self.assertEqual(os.read(ready, 1), b"!")
            os.close(master)
            master = None
            self.assertEqual(os.waitpid(child, os.WNOHANG), (0, 0))
            os.close(duplicate)
            duplicate = None
            _, status = os.waitpid(child, 0)
            self.assertEqual(os.waitstatus_to_exitcode(status), -signal.SIGHUP)
        finally:
            for fd in (ready, master, duplicate):
                if fd is not None:
                    os.close(fd)
            try:
                os.waitpid(child, 0)
            except ChildProcessError:
                pass

    def test_hangup_detaches_before_resuming_session_leader(self):
        master, slave = os.openpty()
        with subprocess.Popen(
            [sys.executable, "-c", """
import errno, fcntl, os, signal, termios
fcntl.ioctl(0, termios.TIOCSCTTY, 0)
signal.signal(signal.SIGHUP, signal.SIG_IGN)
os.close(os.open('/dev/tty', os.O_RDONLY))
os.kill(os.getpid(), signal.SIGSTOP)
try:
    os.close(os.open('/dev/tty', os.O_RDONLY))
except OSError as exc:
    assert exc.errno in (errno.ENXIO, errno.ENOTTY)
else:
    raise AssertionError('session still has controlling terminal')
"""],
            stdin=slave, start_new_session=True,
        ) as child:
            os.close(slave)
            try:
                _, status = os.waitpid(child.pid, os.WUNTRACED)
                self.assertTrue(os.WIFSTOPPED(status))
                os.close(master)
                master = None
                self.assertEqual(child.wait(timeout=2), 0)
            finally:
                if master is not None:
                    os.close(master)
                if child.poll() is None:
                    child.kill()

    def test_blocked_slave_read_observes_hangup(self):
        master, slave = os.openpty()
        with subprocess.Popen(
            [sys.executable, "-c", """
import errno, os
os.write(1, b'!')
try:
    os.read(0, 1)
except OSError as error:
    assert error.errno == errno.EIO
else:
    raise AssertionError('expected EIO for blocked read')
assert os.read(0, 1) == b''
"""],
            stdin=slave, stdout=subprocess.PIPE, start_new_session=True,
        ) as child:
            os.close(slave)
            try:
                self.assertTrue(select.select([child.stdout], [], [], 2)[0])
                self.assertEqual(child.stdout.read(1), b"!")
                deadline = time.monotonic() + 2
                while "S (sleeping)" not in Path(f"/proc/{child.pid}/status").read_text():
                    if time.monotonic() >= deadline:
                        self.fail("slave reader did not block")
                    time.sleep(0.01)
                os.close(master)
                master = None
                child.communicate(timeout=2)
                self.assertEqual(child.returncode, 0)
            finally:
                if master is not None:
                    os.close(master)
                if child.poll() is None:
                    child.kill()

    def test_connected_udp_refusal(self):
        with socket.socket(type=socket.SOCK_DGRAM) as client:
            client.bind(("127.0.0.1", 0))
            with socket.socket(type=socket.SOCK_DGRAM) as server:
                server.bind(("127.0.0.1", 0))
                peer = server.getsockname()
                client.connect(peer)
                server.settimeout(1)
                client.send(b"delivered")
                self.assertEqual(server.recv(64), b"delivered")
                self.assertEqual(client.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR), 0)

            client.setblocking(False)
            poller = select.poll()
            poller.register(client, select.POLLIN)
            for operation in ("getsockopt", "recv", "send"):
                with self.subTest(operation=operation):
                    self.assertEqual(client.send(b"query"), 5)
                    self.assertEqual(poller.poll(1000), [(client.fileno(), select.POLLERR)])
                    if operation == "getsockopt":
                        self.assertEqual(
                            client.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR), errno.ECONNREFUSED
                        )
                    else:
                        with self.assertRaises(ConnectionRefusedError):
                            if operation == "recv":
                                client.recv(64)
                            else:
                                client.send(b"retry")
                    self.assertEqual(client.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR), 0)
                    self.assertEqual(poller.poll(0), [])

    def test_udp_unconnected_and_self_delivery(self):
        with socket.socket(type=socket.SOCK_DGRAM) as client:
            client.bind(("127.0.0.1", 0))
            with socket.socket(type=socket.SOCK_DGRAM) as server:
                server.bind(("127.0.0.1", 0))
                peer = server.getsockname()
            client.sendto(b"unconnected", peer)
            self.assertEqual(client.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR), 0)
            client.connect(client.getsockname())
            client.settimeout(1)
            client.send(b"self")
            self.assertEqual(client.recv(64), b"self")
            self.assertEqual(client.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR), 0)

    def test_udp_only_connected_peer_reports_refusal(self):
        with socket.socket(type=socket.SOCK_DGRAM) as client, socket.socket(type=socket.SOCK_DGRAM) as server:
            server.bind(("127.0.0.1", 0))
            client.connect(server.getsockname())
            with socket.socket(type=socket.SOCK_DGRAM) as other:
                other.bind(("127.0.0.1", 0))
                closed = other.getsockname()
            client.sendto(b"alternate", closed)
            self.assertEqual(client.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR), 0)
            client.connect(closed)
            client.settimeout(1)
            client.send(b"connected")
            with self.assertRaises(ConnectionRefusedError):
                client.recv(64)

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

    def test_mapped_tcp_loopback(self):
        for bind_addr in ("0.0.0.0", "127.0.0.1"):
            with self.subTest(bind_addr=bind_addr), socket.socket() as listener:
                listener.bind((bind_addr, 0))
                listener.listen()
                listener.settimeout(2)
                port = listener.getsockname()[1]
                with socket.socket(socket.AF_INET6) as client:
                    client.setblocking(False)
                    target = ("::ffff:127.0.0.1", port, 0, 0)
                    self.assertEqual(client.connect_ex(target), errno.EINPROGRESS)
                    self.assertEqual(select.select([], [client], [], 2)[1], [client])
                    self.assertEqual(client.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR), 0)
                    self.assertEqual(client.getpeername(), target)
                    client.settimeout(2)
                    with listener.accept()[0] as peer:
                        peer.settimeout(2)
                        self.assertEqual(peer.getsockname(), ("127.0.0.1", port))
                        addr, source_port = peer.getpeername()
                        self.assertEqual(addr, "127.0.0.1")
                        self.assertEqual(client.getsockname(), (target[0], source_port, 0, 0))
                        client.sendall(b"x")
                        self.assertEqual(peer.recv(1), b"x")
                        peer.sendall(b"y")
                        self.assertEqual(client.recv(1), b"y")

    def test_mapped_tcp_refusal(self):
        with socket.socket() as reserved:
            reserved.bind(("127.0.0.1", 0))
            port = reserved.getsockname()[1]
            for address in ("::ffff:127.0.0.1", "::ffff:0.0.0.0"):
                with self.subTest(address=address), socket.socket(socket.AF_INET6) as client:
                    client.setblocking(False)
                    self.assertEqual(client.connect_ex((address, port)), errno.EINPROGRESS)
                    self.assertEqual(select.select([], [client], [], 2)[1], [client])
                    self.assertEqual(client.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR),
                                     errno.ECONNREFUSED)
                    self.assertEqual(client.getsockopt(socket.SOL_SOCKET, socket.SO_ERROR), 0)
                    with self.assertRaises(OSError) as error:
                        client.getpeername()
                    self.assertEqual(error.exception.errno, errno.ENOTCONN)

    def test_mapped_tcp_preserves_ipv6_binding(self):
        with socket.socket(socket.AF_INET6) as client:
            client.bind(("::1", 0))
            source = client.getsockname()
            client.settimeout(2)
            with socket.socket() as listener:
                listener.bind(("127.0.0.1", 0))
                listener.listen()
                target = ("::ffff:127.0.0.1", listener.getsockname()[1])
                self.assertEqual(client.connect_ex(target), errno.ENETUNREACH)
                self.assertEqual(client.getsockname(), source)
                self.assertFalse(select.select([listener], [], [], 0)[0])
            with socket.socket(socket.AF_INET6) as listener:
                listener.bind(("::1", 0))
                listener.listen()
                listener.settimeout(2)
                client.connect(listener.getsockname())
                with listener.accept()[0] as peer:
                    self.assertEqual(peer.getpeername(), source)
                    self.assertEqual(client.getpeername(), listener.getsockname())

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

    def test_reuse_after_server_close(self):
        port = 0
        clients = [(socket.AF_INET, "127.0.0.1"), (socket.AF_INET6, "::ffff:127.0.0.1")]
        for i in range(50):
            family, host = clients[i % 2]
            with self.subTest(iteration=i), socket.socket() as listener, socket.socket(family) as client:
                listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                listener.bind(("0.0.0.0", port))
                port = listener.getsockname()[1]
                listener.listen()
                listener.settimeout(2)
                client.settimeout(2)
                client.connect((host, port))
                with listener.accept()[0] as peer:
                    peer.settimeout(2)
                    self.assertEqual(peer.getsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR), 1)
                    peer.sendall(b"a")
                    self.assertEqual(client.recv(1), b"a")
                    if i % 4 < 2:
                        listener.close()
                self.assertEqual(client.recv(1), b"")
                client.close()

    def test_reuse_inherited_at_connection(self):
        for reuse in (0, 1):
            with self.subTest(reuse=reuse), socket.socket() as listener, socket.socket() as client:
                listener.bind(("127.0.0.1", 0))
                address = listener.getsockname()
                listener.listen()
                listener.settimeout(2)
                listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, reuse)
                client.settimeout(2)
                client.connect(address)
                self.assertEqual(select.select([listener], [], [], 2)[0], [listener])
                listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1 - reuse)
                with listener.accept()[0] as peer, socket.socket() as replacement:
                    self.assertEqual(peer.getsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR), reuse)
                    listener.close()
                    replacement.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                    if not reuse:
                        with self.assertRaises(OSError) as error:
                            replacement.bind(address)
                        self.assertEqual(error.exception.errno, errno.EADDRINUSE)
                        peer.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                    replacement.bind(address)
                    replacement.listen()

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
                with socket.socket() as later:
                    later.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                    with self.assertRaises(OSError) as error:
                        later.bind((second, a.getsockname()[1]))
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

    def test_bash_readline_and_interrupt(self):
        pid, master = os.forkpty()
        if not pid:
            signal.alarm(8)
            try:
                os.execve("/bin/bash", ["bash", "--noprofile", "--norc", "-i"],
                          {"PS1": "ready> ", "TERM": "dumb", "HISTFILE": "/dev/null"})
            finally:
                os._exit(127)

        def receive_until(suffix):
            data = bytearray()
            deadline = time.monotonic() + 2
            while not data.endswith(suffix):
                remaining = deadline - time.monotonic()
                self.assertGreater(remaining, 0, data)
                self.assertTrue(select.select([master], [], [], remaining)[0], data)
                chunk = os.read(master, 4096)
                self.assertTrue(chunk, data)
                data.extend(chunk)
            return data

        try:
            prompt = b"ready> "
            self.assertNotIn(b"no job control", receive_until(prompt))
            os.write(master, b"echo discarded")
            receive_until(b"echo discarded")
            # Readline can still be redrawing after the last echoed byte.
            deadline = time.monotonic() + 2
            while "S (sleeping)" not in Path(f"/proc/{pid}/status").read_text():
                self.assertLess(time.monotonic(), deadline, "Bash did not wait for input")
                time.sleep(0.01)
            os.write(master, b"\x03")
            self.assertNotIn(b"\r\ndiscarded\r\n", receive_until(prompt))
            os.write(master, b"echo ACD\x1b[D\x1b[DB\r")
            self.assertIn(b"\r\nABCD\r\n", receive_until(prompt))
            os.write(master, b"\x04")
            _, status = os.waitpid(pid, 0)
            pid = None
            self.assertEqual(os.waitstatus_to_exitcode(status), 0)
        finally:
            os.close(master)
            if pid is not None:
                try:
                    os.kill(pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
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
