"""Disposable Unix-socket HTTP upstream; report exactly what nginx sent."""
import json
import os
import socketserver
import sys
from http.server import BaseHTTPRequestHandler


class ReviewStub(BaseHTTPRequestHandler):
    def respond(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        result = json.dumps({
            "method": self.command,
            "path": self.path,
            "serials": self.headers.get_all("X-Review-Certificate", []),
            "headers": {name.lower(): value for name, value in self.headers.items()},
            "body": body.decode(),
        })
        with open(sys.argv[2], "a", encoding="utf-8") as log:
            print(result, file=log)
        encoded = result.encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)

    do_GET = do_POST = do_HEAD = do_OPTIONS = respond

    def log_message(self, *_):
        pass


os.umask(0o077)
with socketserver.UnixStreamServer(sys.argv[1], ReviewStub) as server:
    os.chmod(sys.argv[1], 0o600)
    server.serve_forever()
