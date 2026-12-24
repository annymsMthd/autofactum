"""Offline relay HTTP framing tests (disposable Unix socket and loopback stub)."""
import http.client
import os
from pathlib import Path
import socket
import socketserver
import subprocess
import sys
import tempfile
import threading
import time
import unittest


RELAY = Path(__file__).with_name("litellm-relay.py").resolve()
PATH = "/v1/chat/completions"
REQUEST = b'{"model":"factory-coding"}'
COMPLETION = b'{"choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"fixture"}}]}'
BOOTSTRAP = """
import http.client
import runpy
import sys

connect = http.client.HTTPConnection
script, root, port = sys.argv[1:]

def loopback_stub(host, original_port, **kwargs):
    if (host, original_port) != ("127.0.0.1", 4400):
        raise ValueError("unexpected upstream")
    return connect(host, int(port), **kwargs)

http.client.HTTPConnection = loopback_stub
sys.argv = [script, root]
runpy.run_path(script, run_name="__main__")
"""


class UnixConnection(http.client.HTTPConnection):
    def __init__(self, address):
        super().__init__("localhost", timeout=3)
        self.address = os.fspath(address)

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(self.timeout)
        self.sock.connect(self.address)


class RelayTest(unittest.TestCase):
    def trial(self, framing, payload, status, body, event):
        import http.server

        requests = []

        class Stub(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_POST(self):
                requests.append((self.path, self.rfile.read(int(self.headers["Content-Length"]))))
                self.send_response(200)
                if framing is not None:
                    self.send_header(*framing)
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(payload)

        with tempfile.TemporaryDirectory(prefix="relay-test-") as temporary:
            root = Path(temporary)
            for folder in ("litellm-host", "litellm-worker", "peers", ".config/autofactum/litellm-canary"):
                (root / folder).mkdir(parents=True)
            for name, value in (
                ("litellm-host/request.json", REQUEST),
                ("litellm-worker/token", b"synthetic-worker-token"),
                (".config/autofactum/litellm-canary/master", b"synthetic-stub-key"),
            ):
                fd = os.open(root / name, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
                with os.fdopen(fd, "wb") as output:
                    output.write(value)

            with socketserver.TCPServer(("127.0.0.1", 0), Stub) as stub:
                stub.timeout = 4
                thread = threading.Thread(target=stub.handle_request)
                thread.start()
                try:
                    with subprocess.Popen(
                        [sys.executable, "-c", BOOTSTRAP, str(RELAY), str(root),
                         str(stub.server_address[1])],
                        env={**os.environ, "HOME": str(root)},
                    ) as relay:
                        try:
                            address = root / "peers/litellm.sock"
                            deadline = time.monotonic() + 3
                            while not address.exists():
                                self.assertIsNone(relay.poll())
                                self.assertLess(time.monotonic(), deadline)
                                time.sleep(0.01)
                            client = UnixConnection(address)
                            try:
                                client.request("POST", PATH, REQUEST, {
                                    "Authorization": "Bearer synthetic-worker-token",
                                    "Content-Type": "application/json",
                                })
                                with client.getresponse() as response:
                                    self.assertEqual((response.status, response.read()), (status, body))
                            finally:
                                client.close()
                        finally:
                            relay.terminate()
                finally:
                    thread.join()
            self.assertEqual(requests, [(PATH, REQUEST)])
            self.assertEqual((root / "litellm-host/events").read_text().splitlines(),
                             ["claimed", "submitted", "upstream-http-200", event])

    def test_rejects_valid_json_with_overstated_content_length(self):
        self.trial(("Content-Length", str(len(COMPLETION) + 1)),
                   COMPLETION, 502, b"", "upstream-rejected")

    def test_preserves_complete_bounded_body(self):
        for framing, payload in [
            (("Content-Length", str(len(COMPLETION))), COMPLETION),
            (("Transfer-Encoding", "chunked"),
             b"%x\r\n" % len(COMPLETION) + COMPLETION + b"\r\n0\r\n\r\n"),
            (None, COMPLETION),
        ]:
            with self.subTest(framing=framing):
                self.trial(framing, payload, 200, COMPLETION, "completion-returned")


if __name__ == "__main__":
    unittest.main()
