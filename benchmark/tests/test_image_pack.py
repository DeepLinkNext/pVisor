"""Image Pack benchmark fixtures, independent of Docker and KVM."""

import hashlib
import http.client
import json
import sys
import tempfile
import threading
import unittest
from contextlib import redirect_stdout
from http.server import ThreadingHTTPServer
from io import StringIO
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "storage"))
from pack_report import paired_difference  # noqa: E402
from pack_source import Source, digest, inventory  # noqa: E402


class ImagePackTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        self.oci = root / "oci"
        self.oci.mkdir()
        config = hashlib.sha256(b"config").hexdigest()
        (self.oci / config).write_bytes(b"config")
        manifest = self.oci / "manifest.json"
        desc = dict(digest="sha256:" + config, size=6, mediaType="application/json")
        manifest.write_text(json.dumps(dict(config=desc, layers=[], mediaType="application/json")))
        image = json.dumps(
            dict(
                digest="sha256:" + digest(manifest),
                id=desc["digest"],
                platform="linux/amd64",
                cache=dict(handle="pvisor-image-pack:v1:test"),
            )
        ).encode()
        self.pack = root / hashlib.sha256(image).hexdigest()
        self.pack.mkdir()
        (self.pack / "image.json").write_bytes(image)
        (self.pack / "chunk").write_bytes(b"0123456789")

    def test_fixture_counts_response_body_not_object_length(self):
        output = StringIO()
        with ThreadingHTTPServer(("127.0.0.1", 0), Source) as server, redirect_stdout(output):
            server.files = inventory(self.oci, self.pack)
            worker = threading.Thread(target=server.serve_forever)
            worker.start()
            client = http.client.HTTPConnection(*server.server_address, timeout=3)
            try:
                key = f"/{self.pack.name}/chunk"
                client.request("GET", key, headers={"Range": "bytes=2-5"})
                response = client.getresponse()
                self.assertEqual(response.status, 206)
                self.assertEqual(response.getheader("Content-Range"), "bytes 2-5/10")
                self.assertEqual(response.read(), b"2345")
                client.request("GET", key, headers={"Range": "bytes=15-"})
                self.assertEqual(client.getresponse().status, 416)
            finally:
                client.close()
                server.shutdown()
                worker.join()
        self.assertEqual(json.loads(output.getvalue()), dict(path=key, offset=2, bytes=4))

    def test_rejects_other_source_manifest(self):
        path = self.oci / "manifest.json"
        path.write_text(path.read_text() + "\n")
        with self.assertRaisesRegex(ValueError, "manifest differ"):
            inventory(self.oci, self.pack)

    def test_report_pairs_before_taking_median(self):
        rows = [
            {arm: {"cold": {"ready_ns": ms * 1_000_000}} for arm, ms in zip("ab", pair)}
            for pair in [(100, 10), (20, 15), (3, 1)] * 10
        ]
        self.assertEqual(paired_difference(rows, "a", "b")[0], 5)
