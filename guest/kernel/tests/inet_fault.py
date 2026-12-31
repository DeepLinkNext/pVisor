# SPDX-License-Identifier: MPL-2.0
"""Exercise IPv4 user copies into untouched pages while the VMAR changes."""

import mmap
import socket
import threading
import unittest
from contextlib import nullcontext


def new_page():
    return mmap.mmap(-1, mmap.PAGESIZE, flags=mmap.MAP_ANONYMOUS | mmap.MAP_PRIVATE)


def churn(stop):
    while not stop.is_set():
        new_page().close()


class SocketFault(unittest.TestCase):
    def test_cold_user_buffers(self):
        stop = threading.Event()
        thread = threading.Thread(target=churn, args=(stop,))
        thread.start()
        try:
            for kind in (socket.SOCK_DGRAM, socket.SOCK_STREAM):
                with self.subTest(kind=kind):
                    self.transfer(kind)
        finally:
            stop.set()
            thread.join()

    def transfer(self, kind):
        with socket.socket(type=kind) as client, socket.socket(type=kind) as server:
            server.bind(("127.0.0.1", 0))
            stream = kind == socket.SOCK_STREAM
            if stream:
                server.listen()
            server.settimeout(3)
            client.settimeout(3)
            client.connect(server.getsockname())
            with server.accept()[0] if stream else nullcontext(server) as peer:
                peer.settimeout(3)
                for i in range(64):
                    with new_page() as buf, memoryview(buf)[:32] as part:
                        sent = client.sendmsg([b"", part]) if i % 2 else client.send(part)
                        self.assertEqual(sent, 32)
                        self.assertEqual(peer.recv(32), bytes(32))
                    with new_page() as buf, memoryview(buf)[:32] as part:
                        self.assertEqual(client.send(b"x" * 32), 32)
                        if i % 2:
                            received = peer.recvmsg_into([bytearray(), part])[0]
                        else:
                            received = peer.recv_into(part)
                        self.assertEqual(received, 32)
                        self.assertEqual(part, b"x" * 32)


if __name__ == "__main__":
    unittest.main()
