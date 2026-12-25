"""Black-box checks against the disposable ingress. Never print response data."""
import hashlib
import http.client
import json
import os
from pathlib import Path
import secrets
import selectors
import shutil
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
foreign_factory = secrets.token_hex(32)
tokens = (reviewer, wrong_repo, expired, ungranted, foreign_factory)
run_path = f"/v1/runs/{run}"
foreign_run = str(uuid.UUID(int=uuid.UUID(run).int ^ 1))
catalog = run_path + "/review-evidence"
image = catalog + f"/80/{head}/review.png"
legacy = catalog + "/review.png"
changed_head = "f" * 40
foreign_branch = (
    f"autofactum/artifact-{uuid.UUID(foreign_run).hex}-"
    f"{hashlib.sha256(b'pr').hexdigest()}"
)
foreign_pull = root / "pr" / "foreign-pull.json"
foreign_pull.write_text(json.dumps({
    "number": 81,
    "state": "open",
    "head": {
        "sha": head,
        "ref": foreign_branch,
        "repo": {"full_name": "fixture/repo"},
    },
    "base": {
        "sha": "c" * 40,
        "ref": "main",
        "repo": {"full_name": "fixture/repo"},
    },
}))
foreign_pull.chmod(0o600)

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
        (token_sha256, run_id, repository, expires_at, factory_id)
        SELECT decode('{hashed(token)}','hex'), id, '{repository}',
               now() + interval '{lifetime}', factory_id
        FROM workflow_runs WHERE id = '{run}'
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

# Build an otherwise complete authorization chain in a disabled Factory. The
# real HTTPS API is bound to the enabled default Factory and must not disclose
# that the foreign Run or its evidence exists.
source_action = sql(f"""SELECT encode(action_sha256, 'hex')
    FROM candidate_evidence_publications
    WHERE run_id = '{run}' AND factory_id = autofactum_default_factory_id();""")
foreign_action = "46" * 32
source_slot = root / "evidence" / "published" / source_action
foreign_slot = root / "evidence" / "published" / foreign_action
record = json.loads((source_slot / "receipt.json").read_bytes())
record["action_sha256"] = [0x46] * 32
record["test"]["candidate"]["identity"]["run_id"] = foreign_run
record["pr"]["number"] = 81
record_bytes = json.dumps(record, separators=(",", ":")).encode()
foreign_record = hashlib.sha256(record_bytes).hexdigest()
foreign_slot.mkdir(mode=0o700)
for source in source_slot.iterdir():
    if source.name != "receipt.json":
        shutil.copyfile(source, foreign_slot / source.name)
        (foreign_slot / source.name).chmod(0o600)
(foreign_slot / "receipt.json").write_bytes(record_bytes)
(foreign_slot / "receipt.json").chmod(0o600)

foreign_blueprint = str(uuid.uuid4())
assert sql(f"""
WITH foreign_factory AS (
    INSERT INTO factories(slug, display_name, is_default, enabled)
    VALUES('disabled-https-{foreign_blueprint}', 'Disabled HTTPS Fixture', false, false)
    RETURNING id
), blueprint AS (
    INSERT INTO blueprint_versions
        (id, name, version, definition, content_sha256, factory_id)
    SELECT '{foreign_blueprint}', 'disabled-https-{foreign_blueprint}', 'one',
           '{{}}'::jsonb, decode('{'41' * 32}', 'hex'), id
      FROM foreign_factory
    RETURNING factory_id
), foreign_workflow AS (
    INSERT INTO workflow_runs
        (id, blueprint_version_id, status, input, input_sha256, factory_id)
    SELECT '{foreign_run}', '{foreign_blueprint}', source.status,
           source.input, source.input_sha256, blueprint.factory_id
      FROM workflow_runs source CROSS JOIN blueprint
     WHERE source.id = '{run}'
       AND source.factory_id = autofactum_default_factory_id()
    RETURNING factory_id
), node AS (
    INSERT INTO node_executions
        (run_id, node_id, status, attempt, output, factory_id)
    SELECT '{foreign_run}', 'pr', 'succeeded', source.attempt,
           '{{"number":81,"headSha":"{head}"}}'::jsonb,
           foreign_workflow.factory_id
      FROM node_executions source CROSS JOIN foreign_workflow
     WHERE source.run_id = '{run}' AND source.node_id = 'pr'
       AND source.factory_id = autofactum_default_factory_id()
), approval AS (
    INSERT INTO approval_requests
        (id, run_id, node_id, policy, action_sha256, status, decided_at,
         decided_by, expires_at, factory_id)
    SELECT gen_random_uuid(), '{foreign_run}', 'pr', source.policy,
           decode('{foreign_action}', 'hex'), source.status, source.decided_at,
           source.decided_by, source.expires_at, foreign_workflow.factory_id
      FROM approval_requests source CROSS JOIN foreign_workflow
     WHERE source.run_id = '{run}' AND source.node_id = 'pr'
       AND source.factory_id = autofactum_default_factory_id()
), publication AS (
    INSERT INTO candidate_evidence_publications
        (run_id, node_id, repository, pull_request_number, head_sha,
         action_sha256, record_sha256, factory_id)
    SELECT '{foreign_run}', 'pr', source.repository,
           81, source.head_sha, decode('{foreign_action}', 'hex'),
           decode('{foreign_record}', 'hex'), foreign_workflow.factory_id
      FROM candidate_evidence_publications source CROSS JOIN foreign_workflow
     WHERE source.run_id = '{run}' AND source.node_id = 'pr'
       AND source.factory_id = autofactum_default_factory_id()
), grant_row AS (
    INSERT INTO candidate_evidence_read_grants
        (token_sha256, run_id, repository, expires_at, factory_id)
    SELECT decode('{hashed(foreign_factory)}', 'hex'), '{foreign_run}',
           source.repository, now() + interval '1 hour', foreign_workflow.factory_id
      FROM candidate_evidence_publications source CROSS JOIN foreign_workflow
     WHERE source.run_id = '{run}' AND source.node_id = 'pr'
       AND source.factory_id = autofactum_default_factory_id()
), settings AS (
    INSERT INTO automation_settings
        (singleton, target_repository, workflow_repository, workflow_path,
         workflow_ref, factory_id)
    SELECT source.singleton, source.target_repository, source.workflow_repository,
           source.workflow_path, source.workflow_ref, foreign_workflow.factory_id
      FROM automation_settings source CROSS JOIN foreign_workflow
     WHERE source.factory_id = autofactum_default_factory_id()
)
INSERT INTO github_app_connections
    (singleton, app_id, app_slug, installation_id, repositories,
     pem_sha256, factory_id)
SELECT source.singleton, source.app_id, source.app_slug, source.installation_id,
       source.repositories, source.pem_sha256, foreign_workflow.factory_id
  FROM github_app_connections source CROSS JOIN foreign_workflow
 WHERE source.factory_id = autofactum_default_factory_id()
RETURNING 1;
""") == "1"
foreign_catalog = f"/v1/runs/{foreign_run}/review-evidence"
for path in (
    foreign_catalog,
    foreign_catalog + f"/81/{head}/review.png",
    foreign_catalog + "/review.png",
):
    check_private(path, foreign_factory, 404)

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
def browser_checkpoint(browser, expected):
    # Read only fixed status markers (never propagate subprocess output).
    with selectors.DefaultSelector() as ready:
        ready.register(browser.stdout, selectors.EVENT_READ)
        ready.register(browser.stderr, selectors.EVENT_READ)
        deadline = time.monotonic() + 40
        while time.monotonic() < deadline:
            for key, _ in ready.select(max(0, deadline - time.monotonic())):
                line = key.fileobj.readline(256)
                if not line:
                    ready.unregister(key.fileobj)
                elif key.fileobj is browser.stdout and line == expected.encode() + b"\n":
                    return
                elif key.fileobj is browser.stderr and line.startswith(b"Chromium verification failed: "):
                    stage = line.removeprefix(b"Chromium verification failed: ").strip()
                    if stage in (
                        b"untrusted certificate", b"renderer sandbox", b"trusted HTTPS navigation",
                        b"review page JS and real API", b"verified Run response and locked state",
                        b"foreign grant", b"exact authorized screenshot", b"stale head on live recheck",
                        b"restored exact screenshot", b"revoked grant on live recheck",
                    ):
                        raise AssertionError(stage.decode())
            if not ready.get_map():
                break
    raise AssertionError(f"Chromium checkpoint missing: {expected}")


def browser_input(browser, data):
    browser.stdin.write(json.dumps(data).encode() + b"\n")
    browser.stdin.flush()


browser = subprocess.Popen(
    [*compose, "run", "--rm", "--pull", "never", "-T", "--no-deps", "browser"],
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, bufsize=0,
)
try:
    browser_checkpoint(browser, "browser-untrusted-denied")
    browser_input(browser, dict(run=run, head=head, digest=digest, reviewer=reviewer, denied=wrong_repo))
    browser_checkpoint(browser, "browser-exact-opened")

    pull["head"]["sha"] = changed_head
    pull_path.write_text(json.dumps(pull))
    browser_input(browser, "stale")
    for path in (catalog, image, legacy):
        check_private(path, reviewer, 404)
    browser_checkpoint(browser, "browser-stale-cleared")

    pull_path.write_bytes(exact)
    check_private(catalog, reviewer, 200)
    check_private(image, reviewer, 200)
    browser_input(browser, "restored")
    browser_checkpoint(browser, "browser-restored-opened")

    assert sql(f"""DELETE FROM candidate_evidence_read_grants grant_row
        USING workflow_runs run_row
        WHERE grant_row.factory_id = run_row.factory_id
        AND grant_row.run_id = run_row.id
        AND grant_row.token_sha256 = decode('{hashed(reviewer)}','hex')
        AND run_row.id = '{run}' AND grant_row.repository = 'fixture/repo'
        RETURNING 1;""") == "1"
    browser_input(browser, "revoked")
    for path in (catalog, image, legacy):
        check_private(path, reviewer, 404)
        check_private(path, None, 404)
    browser_checkpoint(browser, "browser-revoked-cleared")
    browser.stdin.close()
    assert browser.wait(timeout=10) == 0, "Chromium service did not exit cleanly"
finally:
    # The outer Compose teardown verifies removal even on failure or timeout.
    if browser.poll() is None:
        browser.kill()
        browser.wait(timeout=10)
    for pipe in (browser.stdin, browser.stdout, browser.stderr):
        pipe.close()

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

print("Sandboxed Chromium rendered the exact private screenshot and cleared stale and revoked access.")
