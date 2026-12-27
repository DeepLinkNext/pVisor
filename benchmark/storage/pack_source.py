"""Read-only loopback fixture for the Image Pack and OCI startup comparison."""

import argparse
import hashlib
import json
import re
import socket
import ssl
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def inventory(oci, pack):
    manifest = oci / "manifest.json"
    identity = "sha256:" + digest(manifest)
    image = json.loads(pack.joinpath("image.json").read_text())
    if image["digest"] != identity or image["platform"] != "linux/amd64":
        raise ValueError("Image Pack and OCI manifest differ")
    if digest(pack / "image.json") != pack.name or not image["cache"]["handle"].startswith(
        "pvisor-image-pack:v1:"
    ):
        raise ValueError("expected a pinned Image Pack V1 publication")
    data = json.loads(manifest.read_text())
    if image["id"] != data["config"]["digest"]:
        raise ValueError("image config mismatch")
    files = {
        "/v2/fixture/manifests/" + identity: (manifest, data["mediaType"], identity),
    }
    for obj in [data["config"], *data["layers"]]:
        if not re.fullmatch(r"sha256:[0-9a-f]{64}", obj["digest"]):
            raise ValueError("invalid OCI digest")
        path = oci / obj["digest"].removeprefix("sha256:")
        if "sha256:" + digest(path) != obj["digest"] or path.stat().st_size != obj["size"]:
            raise ValueError("bad OCI blob")
        files["/v2/fixture/blobs/" + obj["digest"]] = (path, obj["mediaType"], obj["digest"])
    for path in pack.rglob("*"):
        if path.is_symlink():
            raise ValueError("symlinks are not publication objects")
        if path.is_file():
            files["/" + str(path.relative_to(pack.parent))] = (path, "application/octet-stream", "")
    return files


class Source(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    disable_nagle_algorithm = True

    def log_message(self, *args):
        pass

    def do_HEAD(self):
        self.serve(False)

    def do_GET(self):
        self.serve(True)

    def serve(self, body):
        key = urlsplit(self.path).path
        if key == "/v2/":
            self.send_response(200)
            self.send_header("Docker-Distribution-API-Version", "registry/2.0")
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        if key not in self.server.files:
            self.send_error(404)
            return
        path, mime, identity = self.server.files[key]
        size = path.stat().st_size
        start, end = 0, size - 1
        partial = self.headers.get("Range")
        if partial:
            match = re.fullmatch(r"bytes=(\d+)-(\d*)", partial)
            if not match:
                self.send_error(416)
                return
            start, end = int(match[1]), min(end, int(match[2] or end))
            if not 0 <= start <= end:
                self.send_error(416)
                return
        self.send_response(206 if partial else 200)
        self.send_header("Content-Type", mime)
        self.send_header("Content-Length", str(end - start + 1))
        self.send_header("Accept-Ranges", "bytes")
        if partial:
            self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
        if identity:
            self.send_header("Docker-Content-Digest", identity)
        self.end_headers()
        if body:
            with path.open("rb") as stream:
                stream.seek(start)
                data = stream.read(end - start + 1)
            self.wfile.write(data)
            print(json.dumps(dict(path=key, offset=start, bytes=len(data))), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for field in ("oci", "pack", "cert", "key"):
        parser.add_argument(field, type=Path)
    parser.add_argument("--port", type=int, default=18573)
    args = parser.parse_args()
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(args.cert, args.key)
    with ThreadingHTTPServer(("127.0.0.1", args.port), Source) as server:
        server.files = inventory(args.oci, args.pack)
        server.socket.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        server.socket = ctx.wrap_socket(server.socket, server_side=True)
        server.serve_forever()
