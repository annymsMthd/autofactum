#!/usr/bin/env python3
"""Check the trusted toolchain inside an already running, disposable runner."""

import argparse
import hashlib
import http.client
import json
import re
from pathlib import Path

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("port", type=int, help="disposable candidate runner's IPv4 loopback port")
parser.add_argument("token_file", type=Path, help="private synthetic runner credential file")
args = parser.parse_args()
if not 1 <= args.port <= 65535:
    parser.error("invalid port")
token = args.token_file.read_text(encoding="ascii").removesuffix("\n")
if not re.fullmatch("[a-f0-9]{64}", token):
    parser.error("invalid synthetic runner credential format")

def execute(machine, script):
    conn = http.client.HTTPConnection("127.0.0.1", args.port, timeout=35)
    try:
        conn.request("POST", "/execute-candidate", json.dumps({
            "machine": machine, "script": script, "args": [],
            "timeout_seconds": 30, "input": None, "source": [],
        }), {"Content-Type": "application/json", "Authorization": "Bearer " + token})
        response = conn.getresponse()
        if response.status != 200:
            raise SystemExit(f"{machine}: candidate runner returned HTTP {response.status}")
        result = json.loads(response.read(65536))
        if result.get("source_sha256") != hashlib.sha256(b"[]").hexdigest():
            raise SystemExit(f"{machine}: incorrect empty snapshot digest")
        return result["output"]
    finally:
        conn.close()

if execute("script.shell", """
set -eu
test ! -w /source
test ! -e /var/lib/autofactum
test ! -e /etc/autofactum
touch /work/disposable
printf true
""") is not True:
    raise SystemExit("shell sandbox probe failed")

checks = execute("script.python", """
import json, re, subprocess
checks = {
    'git': r'git version [0-9]+',
    'cargo': r'cargo 1[.]92[.]0\\b',
    'rustc': r'rustc 1[.]92[.]0\\b',
    'node': r'v22[.]',
    'npm': r'[0-9]+[.]',
    'python3': r'Python 3[.]',
}
result = {}
for tool, expected in checks.items():
    try:
        child = subprocess.run([tool, '--version'], capture_output=True, text=True, timeout=4)
        result[tool] = child.returncode == 0 and bool(re.match(expected, child.stdout))
    except (OSError, subprocess.TimeoutExpired):
        result[tool] = False
try:
    child = subprocess.run(
        ['node', '-e', 'console.log(42)'], capture_output=True, text=True, timeout=4,
    )
    result['node-runtime'] = child.returncode == 0 and child.stdout.strip() == '42'
except (OSError, subprocess.TimeoutExpired):
    result['node-runtime'] = False
print(json.dumps(result))
""")
expected_tools = {"git", "cargo", "rustc", "node", "node-runtime", "npm", "python3"}
if set(checks) != expected_tools:
    raise SystemExit("unexpected toolchain probe response")
for tool, ok in checks.items():
    print(f"{tool}: {'ok' if ok is True else 'missing, incompatible, or unable to start'}")
raise SystemExit(int(not all(checks[tool] is True for tool in expected_tools)))
