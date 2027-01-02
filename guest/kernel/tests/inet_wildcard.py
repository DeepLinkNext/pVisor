"""Run in a disposable Python image guest on a bridge with a known IPv4."""

import errno
import socket
import sys
import unittest

ANY = "0.0.0.0"
LO = "127.0.0.1"
NIC = sys.argv[1]
TCP = socket.SOCK_STREAM
UDP = socket.SOCK_DGRAM


def endpoint(kind):
    sock = socket.socket(socket.AF_INET, kind)
    sock.settimeout(3)
    return sock


class WildcardTests(unittest.TestCase):
    def test_conflicting_secondary_interface_rolls_back_primary(self):
        for kind in (TCP, UDP):
            with self.subTest(kind=kind), endpoint(kind) as exact, endpoint(kind) as wildcard:
                exact.bind((NIC, 0))
                port = exact.getsockname()[1]
                with self.assertRaises(OSError) as failed:
                    wildcard.bind((ANY, port))
                self.assertEqual(failed.exception.errno, errno.EADDRINUSE)
                with endpoint(kind) as local:
                    local.bind((LO, port))
                exact.close()
                wildcard.bind((ANY, port))
                for host in (LO, NIC):
                    with endpoint(kind) as conflict, self.assertRaises(OSError) as failed:
                        conflict.bind((host, port))
                    self.assertEqual(failed.exception.errno, errno.EADDRINUSE)

    def test_tcp_shared_listener(self):
        with endpoint(TCP) as server:
            server.bind((ANY, 0))
            port = server.getsockname()[1]
            server.listen(4)
            with open("/proc/net/tcp", encoding="ascii") as table:
                self.assertEqual(table.read().count(f"00000000:{port:04X}"), 1)
            for host in (NIC, LO):
                with self.subTest(host=host), endpoint(TCP) as client:
                    client.bind((ANY, 0))
                    client.connect((host, port))
                    conn, remote = server.accept()
                    with conn:
                        conn.settimeout(3)
                        self.assertEqual(conn.getsockname(), (host, port))
                        self.assertEqual(client.getsockname(), remote)
                        conn.sendall(b"tcp")
                        self.assertEqual(client.recv(3), b"tcp")
            self.assertEqual(server.getsockname(), (ANY, port))

    def test_mapped_client_to_nic(self):
        with endpoint(TCP) as server, socket.socket(socket.AF_INET6) as client:
            server.bind((ANY, 0))
            server.listen()
            port = server.getsockname()[1]
            client.settimeout(3)
            client.connect((f"::ffff:{NIC}", port))
            conn, remote = server.accept()
            with conn:
                self.assertEqual(remote[0], NIC)
                self.assertEqual(client.getpeername()[0], f"::ffff:{NIC}")

    def test_udp_route_and_reply(self):
        with endpoint(UDP) as server, endpoint(UDP) as client:
            server.bind((ANY, 0))
            client.bind((ANY, 0))
            port = server.getsockname()[1]
            for host in (LO, NIC, LO):
                with self.subTest(host=host):
                    client.sendto(b"query", (host, port))
                    data, remote = server.recvfrom(16)
                    self.assertEqual(data, b"query")
                    self.assertEqual(remote, (host, client.getsockname()[1]))
                    server.sendto(b"reply", remote)
                    self.assertEqual(client.recvfrom(16), (b"reply", (host, port)))


if __name__ == "__main__":
    unittest.main(argv=[sys.argv[0]])
