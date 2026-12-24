"""Black-box checks against the disposable ingress. Never print response data."""
import hashlib
import http.client
import json
import os
from pathlib import Path
import secrets
import ssl
import subprocess
import sys
import time
import uuid

address, run, digest, head, database, *compose = sys.argv[1:]
host, port = address.split(":")
assert host == "127.0.0.1"
run = str(uuid.UUID(run))
root = Path(os.environ["REHEARSAL_ROOT"])
tls = ssl.create_default_context(cafile=root / "ca.crt")
reviewer = secrets.token_hex(32)
wrong_repo = secrets.token_hex(32)
expired = secrets.token_hex(32)
ungranted = secrets.token_hex(32)
tokens = (reviewer, wrong_repo, expired, ungranted)
run_path = f"/v1/runs/{run}"
catalog = run_path + "/review-evidence"
image = catalog + f"/80/{head}/review.png"
legacy = catalog + "/review.png"
changed_head = "f" * 40

def request(path, token=None, context=tls):
    headers = {} if token is None else {"Authorization": f"Bearer {token}"}
    connection = http.client.HTTPSConnection(host, int(port), context=context, timeout=5)
    try:
        connection.request("GET", path, headers=headers)
        response = connection.getresponse()
        body = response.read(8 * 1024 * 1024 + 1)
        assert len(body) <= 8 * 1024 * 1024, "oversized fixture response"
        return response.status, response.headers, body
    finally:
        connection.close()

def sql(statement):
    result = subprocess.run(
        [*compose, "exec", "-T", "postgres", "psql", "-XqAt", "-v", "ON_ERROR_STOP=1",
         "-U", "postgres", "-d", database],
        input=statement, text=True, capture_output=True, timeout=10,
    )
    assert result.returncode == 0, "ACL SQL failed"
    return result.stdout.strip()

def hashed(token):
    return hashlib.sha256(token.encode("ascii")).hexdigest()

def grant(token, repository, lifetime):
    assert sql(f"""INSERT INTO candidate_evidence_read_grants
        (token_sha256, run_id, repository, expires_at)
        VALUES (decode('{hashed(token)}','hex'), '{run}', '{repository}', now() + interval '{lifetime}')
        RETURNING 1;""") == "1"

def check_private(path, token, expected):
    status, headers, body = request(path, token)
    assert status == expected, f"unexpected private review status: {status}, expected {expected}"
    assert headers.get_all("Cache-Control") == ["private, no-store"]
    assert not any(headers.get(h) for h in ("ETag", "Last-Modified", "Age", "Location"))
    assert not any(t in str(headers) or t.encode() in body for t in tokens)
    if expected == 404:
        assert body == b"", "denial returned content"
    return headers, body

for attempt in range(20):
    try:
        if request("/health")[0] == 200:
            break
    except (OSError, http.client.HTTPException):
        pass
    time.sleep(0.5)
else:
    raise AssertionError("verified HTTPS ingress not ready")
try:
    request("/health", context=ssl.create_default_context())
except ssl.SSLCertVerificationError:
    pass
else:
    raise AssertionError("untrusted certificate unexpectedly accepted")

status, headers, body = request(run_path)
assert status == 200 and not any(t in str(headers) for t in tokens)
run_payload = json.loads(body)
assert run_payload["id"] == run and run_payload["status"] == "succeeded"

for path in (catalog, image, legacy):
    check_private(path, None, 404)
    check_private(path, reviewer, 404)
grant(reviewer, "fixture/repo", "5 minutes")
grant(wrong_repo, "foreign/repo", "5 minutes")
grant(expired, "fixture/repo", "-5 minutes")
for token in (wrong_repo, expired, ungranted):
    for path in (catalog, image, legacy):
        check_private(path, token, 404)
check_private(catalog.replace(run, str(uuid.uuid4())), reviewer, 404)
check_private(catalog + f"/81/{head}/review.png", reviewer, 404)
check_private(catalog + f"/80/{changed_head}/review.png", reviewer, 404)
headers, data = check_private(catalog, reviewer, 200)
assert headers["Vary"] == "Authorization"
assert json.loads(data) == {
    "repository": "fixture/repo", "number": 80, "headSha": head, "names": ["review.png"],
}
headers, screenshot = check_private(image, reviewer, 200)
assert headers["Content-Type"] == "image/png"
assert headers["X-Content-Type-Options"] == "nosniff"
assert screenshot.startswith(b"\x89PNG\r\n\x1a\n") and hashlib.sha256(screenshot).hexdigest() == digest

# Warm both URLs first, then require both anonymous and previously authorized
# requests to fail without serving a cached catalog or screenshot.
for path in (catalog, image, legacy):
    check_private(path, None, 404)
pull_path = root / "pr/pull.json"
exact = pull_path.read_bytes()
pull = json.loads(exact)
assert pull["head"]["sha"] == head
pull["head"]["sha"] = changed_head
pull_path.write_text(json.dumps(pull))
for path in (catalog, image, legacy):
    check_private(path, reviewer, 404)
pull_path.write_bytes(exact)
check_private(catalog, reviewer, 200)
check_private(image, reviewer, 200)
assert sql(f"""DELETE FROM candidate_evidence_read_grants
    WHERE token_sha256 = decode('{hashed(reviewer)}','hex')
    AND run_id = '{run}' AND repository = 'fixture/repo' RETURNING 1;""") == "1"
for path in (catalog, image, legacy):
    check_private(path, reviewer, 404)
    check_private(path, None, 404)

# Ordinary surfaces and service logs must not expose private catalog
# metadata, grant credentials, evidence digests or the image response.
events = sql("SELECT coalesce(json_agg(e)::text, '[]') FROM run_events e;").encode()
logs = subprocess.run([*compose, "logs", "--no-color", "api", "ingress", "postgres"],
                      check=True, capture_output=True, timeout=10)
for surface in (body, events, exact, logs.stdout, logs.stderr):
    assert not any(t.encode() in surface for t in tokens)
    assert b"review.png" not in surface and digest.encode() not in surface
    assert b"\x89PNG" not in surface and b"iVBORw0KGgo" not in surface
    assert b"BEGIN RSA PRIVATE KEY" not in surface and b"BEGIN PRIVATE KEY" not in surface
