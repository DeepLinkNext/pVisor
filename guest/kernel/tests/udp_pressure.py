"""Run only in a disposable 64 MiB RNGK Python guest."""

import errno
import socket
import unittest
from contextlib import ExitStack


def udp():
    sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    sock.settimeout(3)
    return sock


class UdpPressure(unittest.TestCase):
    def exhaust(self, operation):
        with ExitStack() as held:
            for port in range(20000, 20512):
                sock = udp()
                try:
                    operation(sock, port)
                except OSError as error:
                    self.addCleanup(sock.close)
                    self.assertEqual(error.errno, errno.ENOBUFS)
                    self.assertEqual(sock.getsockname()[1], 0)
                    return sock, port
                held.enter_context(sock)
        self.fail("expected queue exhaustion in a 64 MiB guest")

    def test_wildcard_bind_releases_port(self):
        receiver, port = self.exhaust(lambda sock, port: sock.bind(("0.0.0.0", port)))
        receiver.bind(("0.0.0.0", port))
        with udp() as sender:
            sender.sendto(b"recovered", ("127.0.0.1", port))
            self.assertEqual(receiver.recv(16), b"recovered")

    def test_connect_retries_implicit_bind(self):
        sender, port = self.exhaust(lambda sock, port: sock.connect(("127.0.0.1", port)))
        with udp() as receiver:
            receiver.bind(("127.0.0.1", port))
            sender.connect(("127.0.0.1", port))
            sender.send(b"recovered")
            self.assertEqual(receiver.recv(16), b"recovered")


if __name__ == "__main__":
    unittest.main()
