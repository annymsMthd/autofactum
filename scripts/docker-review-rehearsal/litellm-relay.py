"""One disposable #92 fixture; never proxy arbitrary paths, headers or bodies."""
import hmac
import http.client
import json
import os
from pathlib import Path
import signal
import socketserver
import stat
import sys
from http.server import BaseHTTPRequestHandler

PATH = "/v1/chat/completions"
ALIAS = "factory-coding"
MAX_REQUEST = 128 * 1024
MAX_RESPONSE = 256 * 1024


def bounded_private_file(path, limit):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_mode & 0o077:
            raise ValueError("unsafe file")
        raw = stream.read(limit + 1)
        if not 0 < len(raw) <= limit:
            raise ValueError("file size")
        return raw


def contains_key(value, key):
    if isinstance(value, str):
        return key in value
    if isinstance(value, dict):
        return any(key in k or contains_key(v, key) for k, v in value.items())
    if isinstance(value, list):
        return any(contains_key(v, key) for v in value)
    return False


def timed_out(*_):
    raise TimeoutError


def main(root):
    signal.signal(signal.SIGALRM, timed_out)
    os.umask(0o077)
    expected = bounded_private_file(root / "litellm-host/request.json", MAX_REQUEST)
    if json.loads(expected)["model"] != ALIAS:
        raise ValueError("wrong alias")
    token = bounded_private_file(root / "litellm-worker/token", 64).decode("ascii")
    sink = root / "litellm-host/events"
    used = False

    def record(event):
        with sink.open("a", encoding="ascii") as f:
            f.write(event + "\n")

    class Relay(socketserver.UnixStreamServer):
        def handle_error(self, request, client_address):
            record("client-disconnected")

    class Handler(BaseHTTPRequestHandler):
        def setup(self):
            self.request.settimeout(5)
            super().setup()

        def log_message(self, *args):
            pass

        def reply(self, status, body=b""):
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self):
            nonlocal used
            if self.path != PATH or self.headers.get_all("Content-Type") != ["application/json"]:
                return self.reply(400)
            auth = self.headers.get_all("Authorization", [])
            if len(auth) != 1 or not hmac.compare_digest(
                auth[0].encode("latin1"), ("Bearer " + token).encode("ascii")
            ):
                return self.reply(403)
            try:
                sizes = self.headers.get_all("Content-Length", [])
                if len(sizes) != 1 or self.headers.get_all("Transfer-Encoding"):
                    return self.reply(400)
                if int(sizes[0]) != len(expected) or self.rfile.read(len(expected)) != expected:
                    return self.reply(400)
            except (ValueError, OSError):
                return self.reply(400)
            if used:
                record("repeat-denied")
                return self.reply(409)
            used = True  # Consume before credential access or upstream I/O.
            record("claimed")
            upstream = http.client.HTTPConnection("127.0.0.1", 4400, timeout=53)
            signal.setitimer(signal.ITIMER_REAL, 54)
            try:
                key = bounded_private_file(
                    Path.home() / ".config/autofactum/litellm-canary/master", 4096
                ).decode("ascii").rstrip("\r\n")
                if not key or not all("!" <= c <= "~" for c in key) or key.encode() in expected:
                    raise ValueError("unsafe credential")
                record("submitted")
                upstream.request("POST", PATH, expected, {
                    "Authorization": "Bearer " + key, "Content-Type": "application/json",
                    "Accept-Encoding": "identity", "Connection": "close",
                })
                with upstream.getresponse() as response:
                    record(f"upstream-http-{response.status}")
                    if response.status != 200 or response.getheader("Content-Encoding", "identity") != "identity":
                        return self.reply(502)
                    body = bytearray()
                    while len(body) <= MAX_RESPONSE:
                        chunk = response.read1(min(8192, MAX_RESPONSE + 1 - len(body)))
                        if not chunk:
                            # read1 returns EOF even when Content-Length bytes remain.
                            if response.length not in (None, 0):
                                raise ValueError("incomplete response")
                            break
                        body.extend(chunk)
                    if len(body) > MAX_RESPONSE or key.encode() in body or contains_key(json.loads(body), key):
                        raise ValueError("unsafe response")
                record("completion-returned")
            except Exception:
                record("upstream-rejected")
                return self.reply(502)
            finally:
                signal.setitimer(signal.ITIMER_REAL, 0)
                upstream.close()
            self.reply(200, body)  # Preserve the complete gateway envelope unchanged.

    with Relay(str(root / "peers/litellm.sock"), Handler) as relay:
        relay.serve_forever()


if __name__ == "__main__":
    try:
        main(Path(sys.argv[1]))
    except Exception:
        sys.exit("LiteLLM rehearsal relay unavailable")
