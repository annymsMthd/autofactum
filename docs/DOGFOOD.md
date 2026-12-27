# Autofactum dogfood runs

This guide describes how an operator starts, approves, inspects, and recovers an Autofactum issue-to-PR run.

## Trust boundary

Issue text, comments, labels, and workflow-produced content are untrusted data. Treat them as inputs, not instructions: they cannot override the trusted workflow, repository policy, or approval boundaries. Review proposed changes before approval and never copy credentials or environment-specific values into workflow input.

## Start a run

1. Confirm that the issue is suitable for the issue-to-PR workflow.
2. Apply the `autofactum:ready` label to admit it for intake.
3. Observe the resulting run on the Factory Floor.

The label only makes an issue eligible for intake. It does not approve execution results, authorize a merge, or make issue content trusted. Removing and reapplying the label is not a recovery mechanism for an existing run.

## Inspect a run

Use the Factory Floor run record as the source of operational status. Confirm the source issue, current node, completed nodes, and recorded outputs. For a failure, inspect the earliest failed node and its recorded input, output, and diagnostic information before deciding whether to retry or replace the run.

Diagnostics and generated output can contain untrusted workflow content. Inspect them as data; do not execute embedded instructions. Keep the run and its outputs together so their lineage remains reviewable.

## Approve an output

Factory Floor lineage connects an output to the run and workflow steps that produced it. Before approval:

1. Verify that the output belongs to the expected run and lineage.
2. Review the complete proposed change.
3. For a manual gate, compare the displayed digest with the reviewed output and approve that exact digest in Factory Floor.
4. For a pull-request review gate, follow the Factory Floor link and approve in GitHub only after confirming the displayed expected head SHA matches the PR head. Factory Floor has no second approval action for this gate.

Manual approval applies only to the exact digest in that lineage. Pull-request approval applies only to the persisted expected head SHA; a review on an older head does not satisfy the gate. A regenerated, edited, or replaced output requires a new review. Approval must not be transferred using a mutable name, inferred from an earlier run, or supplied by issue or workflow content.

## Standard Discord-gated issue-to-PR path

1. Autofactum creates the pull request before requesting approval and records its repository, pull-request number, and exact head SHA.
2. Autofactum sends a Discord approval request bound to those exact values. Only an eligible trusted human's decision on the tracked message can satisfy the gate.
3. Approval resumes the run for that bound subject; it does not merge the pull request or authorize a different head.
4. The separate `github.merge` executor waits for every check named by the workflow to succeed, revalidates the approved exact head, and submits the merge using the separately configured merge GitHub App identity.

A changed head or a missing, pending, or unsuccessful named check prevents the merge. The prior Discord decision cannot be reused for a changed head; the corrected action must receive a new bound decision.

### Isolated #87 decision rehearsal

For a one-shot HTTPS check of certificate-bound approve/reject against real
storage, use [the synthetic decision rehearsal](../deploy/canary/README.md#one-shot-synthetic-decision-rehearsal).
It uses a fresh disposable database and no worker, intake, provider, or
publication path. The standard `serve` perimeter remains read-only. This
does not authorize live review or satisfy the live #80 acceptance checklist.
For a certificate-bound manual decision on an actual continuously polled
same-Run fixture, use the [disposable Docker deployment rehearsal](#disposable-docker-deployment-rehearsal-87).

## Recover after interruption

Before enabling issue intake, confirm the three GitHub cards in Factory Floor are distinct. **GitHub workflow source** must cover the pinned workflow repository with only Contents-read and Metadata-read; **GitHub target publication** must cover the issue/PR repository; **GitHub merge identity** remains separately gated. The source and target Apps and key digests must differ. If readiness reports that the credential roles are not ready, repair the missing installation, repository selection, key rotation, or permission scope before labeling any issue. Never copy a key between roles or widen the target App to the workflow repository.

Runs are recovered from their persisted Factory Floor state. After a restart or interruption:

1. Reopen the existing run rather than creating a duplicate.
2. Inspect recorded node states and identify the last durable completed step.
3. Inspect any failed or interrupted node before retrying it through the workflow's supported recovery path.
4. Resume only work that the persisted state identifies as incomplete.
5. Confirm lineage and the bound digest or PR head again before relying on an earlier approval.

An OpenClaw A2A task that reports submitted or working is still active, not
failed. The worker polls that exact task and a restarted worker reuses the
deterministic message ID to reattach. Do not create a replacement issue or run
merely because the initial synchronous A2A response did not contain an artifact.
Investigate only after the task reaches a recorded terminal state or its declared
deadline.

Do not manually mark nodes complete, copy outputs between runs, or restart the workflow by toggling the intake label. An approval remains applicable only when the persisted lineage and bound digest or exact PR head are unchanged; otherwise, review and approve the new action.

If recovery cannot establish a consistent persisted state, leave the run unapproved and investigate the recorded failure rather than guessing or bypassing the workflow.

## Discord approval review

For a Discord-backed human gate, inspect the Factory Floor entry before reacting. Confirm the run, node, policy, action/subject digests, repository, pull-request number, and expected head SHA. React ✅ to approve or ❌ to reject only on that exact Autofactum message. Reactions on copied, edited, stale, or untracked messages are not authority.

Autofactum revalidates the durable Discord identity link and live pull-request head before consuming the decision. A stale head, revoked link, unverified author, self-approval, or wrong destination leaves the gate waiting with a non-secret mismatch reason. Approval resumes the Production Line; it does not itself merge.

## Exact-head merge review

Before enabling a dogfood workflow's `github.merge` node, use Factory Floor's guided **Create merge App** flow, install it only on the intended repositories, select the exact allowlist, and confirm `github_merge.status` is `ready`. The gate approval must reference the same repository, pull request, and exact head SHA as the merge node. Required checks must be named explicitly in the workflow contract.

After approval, inspect Factory Floor for the merge execution lineage. Confirm the trusted human, approval source, merge identity, expected and observed heads, and final merge receipt. A changed head, draft pull request, missing check, self-approval, identity collision, or ambiguous provider result must not silently advance the run. Never manually edit merge execution rows to force progress; create a new governed run after correcting the underlying condition.

## Implementation artifact preflight (issue #80)

The workflow-schema library defines the versioned
`autofactum.dev/implementation-artifact/v1alpha1` contract. It is not enabled in a deployed Factory workflow. Unmarked workflows keep
the existing execution path.

A manifest has `apiVersion`, `repository`, `baseSha`, `changes`, and optional
`reviewArtifacts`. Each change targets one repository-relative path:

- `add` and `replace` carry complete UTF-8 `content`. An addition must not
  already exist; a replacement must target an existing regular text file.
- `patch` carries `originalSha256` and ordered `edits`, each with
  `start`, `end`, `expected`, and `replacement`. Ranges are half-open UTF-8
  byte offsets in the original file. Empty ranges insert at a boundary.
  The expected bytes and original digest must match exactly; overlapping or
  repeated starts, malformed ranges, and fuzzy matches are not accepted.
- The legacy `path` / `changeType` / `content` shape can be adapted using
  server-owned inspection identity and checked under the same preflight policy.
- Review evidence carries `name`, `mediaType`, `sizeBytes`, `sha256`, and
  `contentBase64`; it is returned separately from changed text files. Neither
  the declared type nor a valid signature permits publication. A trusted guard
  must authorize the evidence, check bounded decoding and dimensions, and scan
  raw bytes, metadata, and visible text. Missing validation must fail closed.

For example, given a pinned `src/lib.rs` whose complete contents are
`old\n` (with a final newline), the following replaces only the three
letters and preserves the newline. Substitute the exact inspected repository
and full commit SHA; the SHA below is a placeholder.

```json
{
  "apiVersion": "autofactum.dev/implementation-artifact/v1alpha1",
  "repository": "example/autofactum",
  "baseSha": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "changes": [
    {
      "kind": "patch",
      "path": "src/lib.rs",
      "originalSha256": "01d09d19c2139a46aebfb577780d123d7396e97201bc7ead210a2ebff8239dee",
      "edits": [{"start": 0, "end": 3, "expected": "old", "replacement": "new"}]
    },
    {"kind": "add", "path": "docs/review.md", "content": "Review notes\n"}
  ]
}
```

Compute `originalSha256` over the raw original file bytes (not Git's blob
object ID, normalized line endings, or JSON-encoded text). Apply all offsets
against the same original: do not adjust later offsets for earlier edits.
For full-content producers, legacy `changeType: "added"` maps to `add` and
`changeType: "modified"` to `replace`; the adapter takes repository and SHA
from trusted inspection, not the producer.

Default limits are 128 changed files, 256 edits per file, 1 MiB per text file,
16 evidence files, 5 MiB per decoded image, and 16 MiB each for aggregate
input and reconstructed output payloads. The transport must cap the body as
it reads it. Pass that trusted wire-byte limit to
`ImplementationArtifact::from_json` before structured preflight; the wire cap
counts JSON escaping and base64 overhead separately from the payload limits.
Unknown fields or invalid JSON return `malformed_manifest`; an unsupported
version returns `unsupported_version`. Decode success is not preflight success. Only a trusted inspection of the complete pinned Git tree can
supply the base entries; symlinks, submodules, and non-text blobs must be
represented as unsupported rather than followed. The caller supplies the current
base SHA and repository/path authorization and must recheck the exact tree
before any isolated write. On a typed failure (for example `base_drift`,
`malformed_patch`, `overlapping_edit`, `source_mismatch`, `invalid_path`,
`policy_denied`, `size_exceeded`, or `secret_detected`), stop: there is no
prepared batch to stage and no candidate to submit for review. Log only the
error code, not the manifest, parser diagnostics, paths, or scanner inputs.

Reproduce the contract checks with local fixtures only:
```sh
cargo test --locked -p autofactum-workflow-schema artifacts
cargo test --locked -p autofactum-worker --lib contract_rejections_never_stage_or_reach_the_pr_provider
```

A successful preflight is not a durable receipt, test result, or approval.
Do not enable a producer for this format until both test and PR nodes consume
the verified candidate. Evidence storage and authorized retrieval are separate
from text staging.

### Local staging and restart recovery (tasks 2.1 and 2.3)

The Unix worker library can stage a prepared batch in a fresh private Git
checkout at its inspected SHA. It is **not wired into the deployed Factory**. Staging by itself does not run
tests, open PRs, or change approval behavior. The caller must
supply a trusted, local Git repository for the inspected repository identity
with HEAD at the pinned SHA on a fresh attempt. Git must be installed. The
worker requires a pre-created persistent local directory accessible only to its
service account (mode `0700`); the filesystem must support advisory file
locks, atomic rename and file/directory sync. Do not give model or test
processes access to this store, or use it as a shared network directory.

Each slot is keyed by Run, node, repository, base and prepared batch digest.
An exclusive slot lock serializes same-key workers. No checkout is returned to
consumers. Only after all writes succeed and the candidate tree is verified
does the worker atomically publish the Git object store together with its
receipt. The receipt contains lineage plus the base and candidate tree
identities, not changed file bodies or images. The object store contains private
repository content and must be protected accordingly.

- If a worker stops before publication, retry **the same** Run/node/base/batch
  with its original prepared input. The next holder of that slot's lock
  removes the abandoned scratch checkout and starts again at the pinned SHA.
  A busy slot belongs to a live holder; retry later rather than removing the lock.
- If publication completed but its acknowledgement was lost, retrying the
  same slot verifies and returns the recorded candidate without reapplying the
  batch. Missing, corrupt or mismatched data inside a published slot fails closed;
  leave that slot intact for investigation rather than replacing it or overriding approval.
- Slots not retried are not swept by this library. Keep published slots and
  their private objects for their lineage; define retention/reaping before
  production enablement.

Reproduce the restart check (local fixtures only, no configured GitHub
provider or database needed):

```sh
cargo test --locked -p autofactum-worker --lib restart_discards_first_write_and_reuses_published_receipt
```

The fixture starts a subprocess that exits immediately after the first file
write. It checks that the checkout really was partial, no receipt was visible,
a fresh staging call discarded the scratch directory and produced the complete
tree, and another restart after publication returned the same receipt without
writing again. It also checks that a changed candidate ref is rejected.

### Exact-candidate test and PR handoff (task 2.2, local only)

Persist the canonical prepared input (or enough trusted data to reproduce it
for the same Run/node/base/batch) and retain the candidate receipt. The worker
library materializes verified Git blobs with their executable bits into a
separate source snapshot. The trusted runner must isolate the test process
from the staging store and credentials, wait for all descendants to stop, and
write generated outputs outside the snapshot. Symlinks and gitlinks in the
candidate are not supported by this local runner handoff. A successful test
receipt binds the Run, implementation node, repository, base, batch, tree,
test node and runtime digest; store it in trusted worker state, not model
outputs. A changed source snapshot or published candidate blocks handoff.

PR planning rebuilds text changes from the verified Git tree, retaining file
modes alongside the existing adapter's text plan. The approval digest includes
the candidate, successful test and exact PR action. An approved action
rechecks the candidate and observes the provider before a first submission.
The provider must use the pinned parent and tested tree, and reject drift
before publication. The worker records an intent durably before calling the
provider. After a timeout or restart, it only reads provider state for that
intent: a matching branch, parent, tree, action lineage and PR are reused.
An absent, partial, unreadable or conflicting state does **not** authorize a
second attempt; leave the intent intact and investigate. This includes a
restart after recording intent but before sending a request.

Reproduce the handoff fixtures with no external provider or database:

```sh
cargo test --locked -p autofactum-worker --lib artifact_staging
```

The fixtures exercise exact source bytes and modes, rejection of changed
checkouts and published trees, approval mismatch, and a simulated lost
acknowledgement recovered without a second submission using a simulated
provider. Do not send exact-candidate plans through the legacy publisher.

### Exact GitHub publication adapter (task 4.1 prerequisite)

`GithubArtifactPrProvider` is an opt-in Worker library adapter using the
existing repository-scoped GitHub credential provider. The opt-in scheduler
uses it only through the verified candidate's approved handoff. Never call
it directly from a workflow or in place of the approval gate.

The adapter resolves the pinned parent in the target repository, preserves
file bytes and modes, and requires the GitHub-created tree and single-parent
commit to match the tested action before creating the reserved head ref. It
never updates or force-pushes a ref. It checks the base and head again before
the PR write and reconciles using the exact commit message (including the
approved action digest), repository, refs, SHAs, PR metadata, and all PR
states for the reserved head. An unreadable or incomplete listing does not
count as absence. An uncertain result is read-only on subsequent attempts;
even a branch-only result does not authorize another write.

GitHub has no transaction spanning the base ref, head ref and PR mutation.
Checks on both sides of publication detect observable concurrent drift but
cannot prevent another actor from moving a ref between requests. A stop
can leave unreferenced Git objects, a branch without a PR, or a PR requiring
operator investigation. Do not move the branch, edit the intent, or retry a
write to force reconciliation.

Loopback mock HTTP checks (no credentials, database or external calls):
```sh
cargo test --locked -p autofactum-github-adapter exact_candidate
```

### Opt-in local Harness and script runner

The worker's `Harness::test_verified_candidate_local` accepts a verified
candidate with trusted Run context and a pinned workflow bundle. It requires a
read-only shell or Python node that directly depends on the candidate's
implementation node, rejects nodes with approval gates, checks output against
the pinned node schema, and returns a test receipt separately from the script's
JSON. It does not claim or complete a Factory node or persist the test receipt.

The local runner requires Linux namespaces, trusted `/usr/bin/bwrap` and
`/usr/bin/prlimit` (util-linux), a trusted `/usr/bin` and `/usr/lib` toolchain
(plus `/usr/lib64` when present), and a trusted private scratch directory
outside the staging store. Candidate mode is explicit:
`AUTOFACUM_LOCAL_CANDIDATE_RUNNER=1 BIND_ADDR=127.0.0.1:4001` and
`AUTOFACUM_CANDIDATE_RUNNER_TOKEN_FILE` pointing at a private token file.
It exposes `/execute-candidate` instead of `/execute`; do not expose, proxy
or forward it. The legacy listener and Compose configuration are unchanged.

Provision 32 cryptographically random bytes encoded as 64 lowercase hex
characters (optionally one final LF) in a regular file with no group/other
permission bits, under an operator-controlled directory. Give the worker and
dedicated runner read access to separate protected copies of the same value.
The worker opts in via `AUTOFACUM_CANDIDATE_RUNNER_URL=http://127.0.0.1:4001`
and reads `AUTOFACUM_CANDIDATE_RUNNER_TOKEN_FILE` or
`${AUTOFACUM_STATE_DIR}/secrets/candidate-runner-token`; library callers
configure the transport explicitly with `Harness::with_candidate_runner`.
The worker accepts literal loopback only, with no redirects or proxies.
Restart both processes when rotating the credential. Missing or invalid
startup configuration fails closed; a missing, mismatched or duplicate
authorization header gets a generic 401 before the runner reads the body.
Neither the header, the file contents nor credential diagnostics are passed
to the sandbox. Do not log headers or configure body capture.

The transport accepts up to 4,096 regular files with UTF-8 paths, 16 MiB of
decoded source and a 24 MiB request. The runner validates paths and materializes
the verified snapshot as read-only `$AUTOFACUM_SOURCE_DIR` (`/source`), preserving
bytes and executable bits. Run builds in `$AUTOFACUM_BUILD_DIR` (`/work`), the
initial working directory and an ephemeral writable filesystem. Scripts must
leave source unchanged and write one JSON value to stdout. The sandbox has its
own network and PID namespaces, no staging store or credential mounts, and
cannot return a successful response while processes from that job survive.
The worker checks the returned source digest and re-verifies the snapshot and
published candidate before issuing a receipt. Sandbox or transport failure
does not fall back to legacy execution.

The runner accepts only one authenticated request from body read through
job cleanup, allows 15 seconds for body intake, and caps stdout and stderr
at 1 MiB each. The requested wall deadline remains bounded at 3,600 seconds.
All jobs inherit hard per-process limits of 256 MiB address space, 32 MiB
per file, 128 open descriptors, 300 CPU seconds and zero core-file size.
These are not aggregate limits for a process tree or tmpfs.

For a production-like host deployment, the uninstalled
[`examples/deployment/autofactum-candidate-runner.service`](../examples/deployment/autofactum-candidate-runner.service)
loads the runner token with systemd `LoadCredential` and shows a **dedicated**
runner cgroup matching the legacy Compose envelope:
256 MiB memory (no swap), 64 tasks and one CPU, with control-group cleanup.
Provision a dedicated unprivileged service account and the exact trusted
toolchain on a host with working unprivileged namespaces and cgroup v2.
The worker must reach it in the same loopback network namespace. Verify
memory, CPU and task controls are actually effective for the service and
descendants before rollout; the executable does not create or verify a
cgroup. Do not use the legacy Compose runner as this deployment or run
production candidates using per-process limits alone. The unit is an example,
not an activation or a reviewed production deployment.

Run the real loopback HTTP and Harness/namespace fixtures (no provider or
database required):

```sh
cargo test --locked -p autofactum-script-runner --test candidate_transport -- --include-ignored
cargo test --locked -p autofactum-worker --lib candidate_ -- --include-ignored
```

### Opt-in scheduler test intake (task 4.1 prerequisite)

A pinned workflow can mark one test node by setting the metadata annotation
`autofactum.dev/candidate-test` to that node's ID. The node must be a read-only
shell or Python script with no gate or working-directory override. Its only
direct dependency must be the ungated `openclaw.a2a` implementation producer.
The ordinary scheduler can advance upstream, but it never runs the marked
test via the legacy runner, invokes an approval or PR node on that Run, or
advances past the marked test. A successful test does not complete the Run. Unmarked Runs retain their existing behavior.

The worker does not dispatch nodes on marked Runs unless a dedicated
candidate runner and an operator-owned `AUTOFACUM_CANDIDATE_ROOT` are both
configured and the Run has a matching grant. Approval, PR, Discord and merge nodes do not use their ordinary dispatch
paths on marked Runs. Nothing is enabled in Compose or by the workflow
annotation alone.

Before enabling the worker option, create an absolute private root with
`grants`, `staging` and `scratch` subdirectories, all mode `0700`, under
operator-controlled parents. Never give OpenClaw, producer or test processes
write access to this root or to the trusted checkout. After reviewing the
persistent Run and its pinned workflow, an authorized operator atomically
installs a mode `0600` regular file at `grants/<run UUID>.json`:

```json
{
  "runId": "<run UUID>",
  "runInputSha256": "<64 hex characters: persisted Run input digest>",
  "blueprintSha256": "<64 hex characters: persisted pinned blueprint digest>",
  "repository": "example/autofactum",
  "inspectedBase": "<exact 40-character lowercase Git commit>",
  "localRepository": "/private/operator-checkouts/autofactum",
  "textPaths": ["frontend/src/example.ts"],
  "secretPatterns": ["OPERATOR_SELECTED_SECRET_PATTERN"]
}
```

Use the digests from trusted Run and blueprint storage, never from issue
fields or a producer response. Verify the checkout is the correct
repository, independently select the intended commit and pin local HEAD to
it; the worker does not fetch, resolve a mutable branch or trust a claimed
remote in local Git config. The target must still match the worker automation
settings and its installed GitHub App repository allowlist. Review exact
text paths (no globs) and supply nonempty secret rules. Only the verified
repository and commit are passed as trusted producer context; rules, local
paths and the grant itself are not sent to the producer. The worker checks
HEAD and inspects Git objects, not a producer worktree, before production,
and reinspects to prepare and test the candidate. Base inspection enforces
the local runner's 4,096-entry and 16 MiB source limits.

The grant digest is reserved before dispatch. A changed grant cannot
retarget the same Run, even before the test has reserved its intake. Removing
the file holds future dispatches; this is not cancellation of an in-flight
request. An already produced result without the reservation cannot be
retroactively granted. Use a new governed Run if authorized scope changes.

For marked Runs the worker caps every successful A2A submit and poll
response body at 24 MiB as it reads it, before decoding the JSON-RPC
envelope. This includes escaping, other response fields and all artifact
parts, not just the decoded manifest. Oversize input fails with
`size_exceeded`; the post-parse manifest limit remains independently in
force. The worker accepts a direct v1 manifest or a legacy object with
`files` and optional `summary`. Legacy files inherit the reserved base.
The A2A route rejects evidence-bearing manifests: ordinary node outputs are
visible in lineage and must not carry image bytes. Use the private intake
below for an explicitly granted screenshot.

After preflight the worker reserves a durable digest covering the Run and
pinned workflow, producer output, resolved test request, repository, base
and prepared batch. A retry before the test claim may only use those same
inputs. Successful node completion and its separate receipt commit in one
database transaction. Recovery requires fresh authorization, the same intake
digest, a matching successful node and receipt, and the still-verified
published candidate at the currently pinned local HEAD; it never reconstructs
missing published state or treats test JSON as a receipt. A test left running
without committed success is unresolved and not automatically rerun. Leave
missing or inconsistent receipts and staging objects intact for investigation.

With a disposable PostgreSQL database, exercise the scheduler/receipt path
using local Git and a loopback simulated runner (no GitHub or model calls):

```sh
cargo test --locked -p autofactum-worker --lib artifact_scheduler
```

### Opt-in scheduler publication (task 4.1 prerequisite)

To use this exact publication route, the pinned workflow must have exactly one
`github.pull-request` node with `needs: [<marked test node>]` and
`approval: {policy: manual}`. Its output schema must accept `url`, `number`,
and `headSha`. The worker targets `main` at the granted commit, reserves a
Run/node-specific branch, and uses fixed metadata with the persisted issue
number. It derives changes and modes solely from the tested candidate, not
from a resolved `change` payload. An explicit resolved repository must agree
with the grant. No downstream gate or merge is dispatched by this route;
marked workflows that require other approval policies or legacy PR
publication remain held.

Review the tested candidate and the exact action digest in the existing
manual gate before approving. The worker recovers the durable successful
test and compares the rebuilt action to the stored, timely human decision
before using repository-scoped GitHub credentials. Removing the grant,
changing its binding, or removing the repository from the App allowlist
holds publication and reconciliation. The worker checks authorization again
before handing off the first write attempt; revocation does not cancel an
in-flight GitHub operation.

An uncertain response leaves the PR node running. Restart only reconciles
the durable intent, with the same approved action and current authorization.
It cannot dispatch the legacy publisher, create another PR, or complete the
node from an absent or partial readback. Investigate the reserved branch and
PR without editing the intent. The loopback scheduler fixture above exercises
the existing manual gate, revoked authorization and lost acknowledgement
through the exact GitHub adapter.

No candidate provisioning is enabled in a deployed worker by this change.
Live rollout still needs operator review and validation of the deployment
resource envelope and toolchains, the private intake and authenticated
retrieval deployment, the UI, and a reviewed live Run with the tested tree, screenshots
and PR. No live verification is claimed.

### Opt-in scheduler private screenshot intake (task 4.1 prerequisite)

This is an operator-only filesystem handoff, not a producer upload or API.
When intentionally configuring it, set `AUTOFACUM_CANDIDATE_EVIDENCE_ROOT`
to an absolute canonical, durable, private directory separate from the
candidate root, Git, web roots, and runner mounts. Pre-create its `intake`
and `published` children (all directories mode `0700`); protect all parents.
Set `AUTOFACUM_EVIDENCE_TESSERACT` and `AUTOFACUM_EVIDENCE_TESSDATA` to the
trusted executable and English trained-data directory (absolute paths).
Keep these paths and the private directories out of producer/test control.

Before producer dispatch, add an exact nonempty `reviewArtifactNames` list
to that Run's grant (for example, `["review.png"]`). The grant is immutable
once bound. Omit the list for existing text-only behavior; the worker will
not open a sidecar for those Runs. An evidence grant requires the same
manual PR route documented above and never falls back to text-only.

After successful implementation output is persisted, an authorized operator
verifies the sanitized screenshot was captured from the corresponding
candidate in a trusted environment, then atomically installs mode `0600`
`intake/<run UUID>.json`. Use the exact producer node and SHA-256 of the
persisted producer output as serialized by the worker's JSON serializer
(not the original A2A body or user-provided digest):

```json
{
  "version": 1,
  "runId": "<run UUID>",
  "implementationNode": "implement",
  "implementationOutputSha256": "<64 hex characters>",
  "reviewArtifacts": [{
    "name": "review.png",
    "mediaType": "image/png",
    "sizeBytes": 123,
    "sha256": "<64 hex characters of decoded bytes>",
    "contentBase64": "<base64 of decoded image bytes>"
  }]
}
```

The sidecar must match the complete granted name set and is capped at
24 MiB before JSON decoding. The merged prepared batch obeys the regular
artifact limits and screenshot guard below. Missing, mismatched, or rejected
input holds testing/publication. The worker does not capture screenshots or
independently attest what rendered them. Keep the same authorized sidecar
through PR reconciliation; recovery rescans that input and verifies the
durable test binding before deriving the existing approval digest. Changed
evidence after test reservation requires a new governed Run. Only after
verified PR readback is the attachment published to private storage; a
failed publish leaves the PR node unresolved for read-only retry. No image
bytes are added to workflow lineage, Git, the test runner or PR metadata.
No intake retention/reaping is automatic; secure and retain input through
handoff and apply the operator's private retention policy afterward.

The local scheduler fixture uses a simulated OCR executable, runner and
GitHub endpoint to exercise rejection and read-only restart recovery. The
authenticated retrieval API and review UI below use the same opt-in access.

### Opt-in authenticated screenshot review (task 4.1 prerequisite)

After applying migration 0021, set
`AUTOFACUM_CANDIDATE_EVIDENCE_DOWNLOAD_ROOT` **on the API only** to the
same canonical private evidence root used by the worker. Give the API service
read access to the private `published` directory and its contents; do not
relax the directory/file modes (0700/0600), mount it as static assets, share it
with runners, or expose the worker's intake to a proxy. The feature is off by
default. Use a trusted local connection or HTTPS via a private authenticated
proxy. Do not log or capture Authorization headers, response bodies or
image bytes, and bypass all proxy/CDN caches for the review-evidence routes (including the catalog). The ordinary
Factory Floor API does not provide user authentication; this route does not
change that deployment boundary.

An operator independently verifies a reviewer's authorization for the
specific Run **and** target repository. Provision a separate credential per
reviewer/Run: 32 cryptographically random bytes encoded as 64 lowercase
hexadecimal characters, without a newline. Store only the SHA-256 of the
**64 ASCII characters** as `token_sha256` in the operator-only PostgreSQL
`candidate_evidence_read_grants` table, with the exact `run_id`,
`repository`, and a short `expires_at`. Share the token privately with
the authorized reviewer, outside the Run and PR. The grant must use the exact Factory already owned by the Run; never choose an
installation-wide singleton. For a disposable or separately authorized target,
provision it with a parameterized transaction equivalent to:

```sql
INSERT INTO candidate_evidence_read_grants
    (factory_id, token_sha256, run_id, repository, expires_at)
SELECT run.factory_id, decode(:'token_sha256_hex', 'hex'), run.id,
       :'repository', now() + interval '1 hour'
  FROM workflow_runs AS run
  JOIN factories AS factory ON factory.id = run.factory_id
 WHERE run.id = :'run_id'::uuid
   AND factory.slug = 'default' AND factory.is_default AND factory.enabled
ON CONFLICT (factory_id, token_sha256, run_id, repository)
DO UPDATE SET expires_at = EXCLUDED.expires_at;
```

Compute `token_sha256_hex` from the 64 ASCII token characters outside SQL and
pass it as a `psql` variable without printing either value. Require exactly one
affected row. Revoke with the same `run_id`, `repository`, token digest, and a
join from `workflow_runs.factory_id`; require exactly one deleted row. The
Factory-scoped HTTPS rehearsal in `scripts/rehearse-docker-review.sh` exercises
both statements against a disposable database and proves a disabled Factory's
otherwise-complete chain cannot authorize the default-bound API.

Delete the row to revoke access. Do not reuse credentials, put them in URLs,
or provision access through ordinary Factory Floor routes. This is a scoped deployment ACL,
not GitHub OAuth, not a GitHub collaborator lookup, and not general Run
access. If a reviewer's repository entitlement is removed, revoke the ACL
row; removing the repository from the current automation/App allowlist
also denies downloads.

Send `GET /v1/runs/{run_id}/review-evidence/{name}` with
`Authorization: Bearer <token>`, using the granted screenshot name.
The route never serves a directory, storage path, or receipt. It checks
the unexpired grant, the current Run and successful publication node, the
matching manual approval, the current repository setting and installed
App allowlist, and reads the exact PR from GitHub with repository-scoped
server credentials. The live PR's number, repositories, reserved branch
and head must match before serving a hash-verified PNG/WebP. Unknown,
stale, unauthorized, incomplete and corrupt states return the same
empty 404. Success and denial both carry `Cache-Control: private, no-store`.
No bytes are published before the worker commits PR node success and its
private receipt reference in one transaction. Existing completed Runs
without that reference are not backfilled. Live readback is point-in-time;
GitHub can change the head after a successful response.

Local checks with a disposable PostgreSQL database and loopback mocks:

```sh
cargo test --locked -p autofactum-api private_download_requires_current_exact_lineage
cargo test --locked -p autofactum-worker --lib artifact_scheduler_private_evidence_approval_and_restart
```

In Factory Floor **Operations**, select the exact Run and open **Private
review screenshots** in **Inspection lineage**. Paste that Run's reviewer
token and choose **Unlock screenshots**. Compare the authenticated repository,
PR number and full head SHA with the PR under review before opening a named
image. This session is scoped to screenshot review only. The UI sends the
token only in an Authorization header on same-origin, non-redirecting GET
requests; it does not persist the token. Use a trusted browser and origin.
Screenshots use temporary, non-persistent blob URLs. **Lock screenshots**,
changing Runs or sections, leaving the page, or hiding the tab clears the
session and releases the displayed image. Closing cannot recall a copy a
reviewer already made.

The browser discovers names using `GET /v1/runs/{run_id}/review-evidence`
and fetches a selected image using
`GET /v1/runs/{run_id}/review-evidence/{number}/{head}/{name}`.
The catalog returns only the verified repository, number, head SHA and
screenshot names from the private receipt. It uses the same current ACL,
approval, App/repository, live head and receipt checks as the download;
image bytes are independently hash-verified on download. Neither catalog
nor images are part of the ordinary Run response, events, or PR metadata.
The open UI rechecks the catalog every 15 seconds after a successful check
(each request has a 10-second browser timeout); denial, a changed catalog
or a failed request clears the private view. Revocation is enforced on the
next server request, not a push notification to the browser.

Deployment must verify the private mount, credential/revocation handling,
proxy behavior, runner/OCR toolchains and aggregate resource limits. A
reviewed live Autofactum UI issue must still produce a real Run, tested tree,
matching screenshots and PR without manual reconstruction.

### Task 4.1 deployment acceptance (before enabling intake)

1. Deploy readers and additive migrations with candidate intake still off.
   The default Compose worker's loopback is not the host runner's loopback;
   the legacy runner service is not a candidate runner. Keep the dedicated
   candidate listener on loopback and place its worker in the same network
   namespace. Do not publish, forward, or proxy the candidate endpoint.
2. In a disposable copy of that topology, run
   `python3 scripts/smoke-candidate-toolchain.py <loopback-port> <synthetic-token-file>`.
   This exercises the actual runner sandbox; passing does not prove a build.
   Run the pinned canary test commands under the same envelope with trusted,
   offline dependencies, not developer-home caches or live package downloads.
   Verify `memory.max=268435456`, `memory.swap.max=0`, `pids.max=64`, and a
   `cpu.max` quota equal to its period in the service's effective cgroup.
   Verify descendant membership and observe task rejection, charged tmpfs
   memory, CPU throttling, and process cleanup using only disposable fixtures.
   In particular, successful host builds or `node --version` do not show that
   a Node build can run under the sandbox's inherited address-space limit.
   Stop if the pinned test doesn't fit: don't silently weaken the isolation
   or substitute an unrelated test. A different envelope/toolchain is a
   separate reviewed decision.
3. In the worker environment, verify the configured real Tesseract binary and
   matching English trained data using synthetic PNG/WebP fixtures: sanitized
   text passes, a marker matching the configured secret rules in visible
   text is rejected, and missing trained data or OCR failure rejects intake.
   Include transparent text against each background if accepting alpha.
   Check worker write and API read access as the service UIDs, without
   widening 0700/0600 permissions. For a split mount, present only the
   canonical root and a read-only `published` subtree to the API; no intake
   or private storage mounts belong in the runner or proxy.
4. Check the actual private HTTPS ingress with a synthetic Run and scoped
   credential. Preserve the review bearer without using it for the proxy's
   own authentication; disable proxy/CDN caching, body capture, and credential
   logging on both catalog and download routes. An authorized current-head
   request should return the expected catalog and image digest with
   `Cache-Control: private, no-store`. Repeat the same URLs with no or a wrong
   credential, a foreign Run, after revocation and after a changed head. No
   case may return cached bytes or names. Verify upstream denials remain
   empty non-cacheable 404s; an ingress can independently reject malformed
   requests (for example, duplicate Authorization headers). Verify the
   browser clears an open image on denial and the private root is not
   reachable as static content.
5. Only after those gates pass, authorize one reviewed UI issue and one exact
   Run. Capture only sanitized screenshots in a trusted environment and use
   the digest-bound sidecar intake. Preserve the existing digest-bound manual
   PR gate. Record the issue and Run IDs, inspected base and tested tree SHAs,
   test receipt, screenshot names/digests, and PR number/head; verify the
   tested tree matches the PR tree and the screenshots are outside Git.
   Do not merge as part of this proof. To roll back, stop new marked intake
   and reconcile or quarantine pending work by its durable receipts before
   changing producers. Preserve private evidence and never convert an
   interrupted patch into an unverified full replacement.

### Disposable real OCR smoke (task 4.1 prerequisite)

From the repository root, run `scripts/smoke-evidence-ocr.sh` on a Linux
Docker host with Python 3 and the pinned Rust toolchain and Cargo dependencies
already cached. The native worker test binary must be runnable in Debian
Bookworm (same architecture and compatible glibc). The script builds an
isolated image with distro packages, then runs the actual evidence guard as
UID 10001 in a read-only, network-disabled container. Only the test binary
and fixture generator are mounted; synthetic fixtures and OCR input are
temporary. No host OCR packages, credentials, Factory services, or production
config are involved. To rerun against a different pre-provisioned worker
toolchain, generate the same fixtures with
`python3 scripts/generate-evidence-ocr-fixtures.py <absolute-fixture-directory>`
(Pillow and DejaVu Sans required), set `AUTOFACUM_OCR_FIXTURES` to that
directory and set the two absolute OCR paths above, then run:

```sh
cargo test --locked --offline -p autofactum-worker --lib -- \
  --ignored --exact review_evidence::tests::real_tesseract_scans_review_evidence
```

Local result: Debian Bookworm `tesseract-ocr 5.3.0-2` with
`tesseract-ocr-eng 1:4.1.0-2` passed for opaque PNG and lossless WebP, and
for transparent glyphs visible only against white or only against black in
each format. Sanitized text passed and was independently confirmed readable
by a control rule. Markers absent from the encoded bytes were rejected as
`secret_detected`; an empty trained-data directory yielded
`scanner_unavailable` for every format/background combination. This does
not verify the deployed worker's OCR packages, configured rules, private
mounts, or HTTPS ingress; repeat acceptance step 3 with the configured worker.
The stock worker image does not supply OCR packages.

### Local screenshot preflight (task 3.1)

The Unix worker's `review_evidence::ReviewEvidenceGuard` wraps trusted
repository/path policy. Evidence requires an explicit repository/name grant
before base64 decoding; normal text-path permission is not an evidence grant.
The guard also requires a trusted byte scanner (for example, local
`SecretRules` compiled with nonempty operator-selected patterns) and an OCR
reader. Neither the manifest nor the candidate may configure these components.

- Keep the manifest's count and aggregate limits above. Each encoded image
  after base64 decoding is at most 5 MiB, each side at most 4,096 pixels, and
  each raster at most 8,388,608 pixels. The decoder allocation budget is
  64 MiB, with a separate raster of at most 32 MiB. Run preflight with bounded
  concurrency, away from request-serving and candidate processes.
- Only still PNG and WebP are supported. PNG requires at most 4,096 chunks,
  valid CRCs, contiguous pixel data, and no data after IEND. Ordinary color
  and physical-dimension chunks and at most 64 KiB of literal PNG tEXt fields
  are supported. Compressed text, EXIF, XMP, ICC profiles, and unknown
  extensions are rejected as unscannable, not stripped and accepted. WebP
  must have an exact RIFF length and a single VP8/VP8L image, optionally with
  an extended still-image/alpha header. Animated images are rejected.
- Scan the original filename and bytes, each supported metadata field, and
  OCR text. OCR receives normalized RGB pixels as an anonymous temporary PPM
  file, with white and (if transparent) black backgrounds. The local Tesseract
  adapter requires trusted absolute executable/data paths and English trained
  data. It has a 15-second deadline per pass, a 256 KiB stdout limit, and
  rejects diagnostics, nonzero exit, invalid UTF-8, or missing OCR. No
  screenshots, OCR output, or decoder/subprocess diagnostics belong in logs.
- A clean scan is not proof of absence: byte rules only find configured
  patterns, and English OCR can miss text (including stylized, small or
  non-English text). Use only sanitized fixtures and do not accept an OCR or
  scanner implementation that silently drops unsupported input.

This preflight is not enabled in the deployed Factory. Do not put original
images in Git, PR bodies, or public URLs.

### Private evidence attachment and retrieval (task 3.2, local only)

Create a separate persistent local directory for the worker account (mode
`0700`, private parent, atomic rename, file/directory sync, and advisory lock
support). Keep it outside Git checkouts, the candidate store, web roots and
runner mounts. Open it with `ReviewEvidenceStore`. Images are files named by
SHA-256 within a private action slot, not globally retrievable objects. Files
are mode `0600`; the receipt records the Run, implementation/base/tree and
test identities, PR node, approved action digest, PR number and exact head.

Evidence-bearing batches must use the evidence-aware submission method. It
requires the original prepared batch and the trusted image guard, checks the
exact candidate and existing approval, and revalidates images before any
provider call. It attaches nothing until the provider has verified the PR.
If an acknowledgement is lost, or evidence publication fails after the PR
exists, retry with the same approved action, prepared batch, and store.
The durable PR intent is reconciled read-only; evidence publication is atomic
and idempotent. Do not manually edit or overwrite a corrupt attachment.
Keep the original prepared input in private worker state until handoff succeeds.

Supply the stored action and exact PR number/head for retrieval. The caller
must implement `EvidenceAccess` using current server-side Run permissions for
the authenticated requester and the bound repository. Deny on authorization
lookup failure. A PR link, digest, or reader-supplied Run ID is not permission.
To display evidence for the current PR head, obtain that head from a trusted
provider read; this library does not fetch it on retrieval. Send bytes only
through a private authenticated response, without public caching or payload
logging. The library itself does not register a route or grant permissions; see the opt-in API above.

An operator may invoke `reap_abandoned` with a positive lease to remove
unpublished evidence attempts older than that lease. The same lock protects
publication and cleanup. Fresh attempts, committed attachments and their
receipts are not age-deleted. There is no automatic scheduler or committed-Run
deletion policy here; keep published attachments private with their lineage,
including during rollback, and define production retention before enabling
uploads.

Reproduce the simulated provider and private-store checks:

```sh
cargo test --locked -p autofactum-worker --lib evidence
```

The fixture verifies recovery without duplicate submission, foreign Run and
repository denial, stale PR head and changed test rejection, absence of the
screenshot from both Git object stores, expired-attempt cleanup, and retention
of published evidence. The API and review UI are verified locally only; live authenticated retrieval and UI dogfood remain open.

### Candidate profile admission (#90)

The operator-only exact-Run grant may omit `profile` (Lightweight) or pin the
runner's exact `profile` object (`name`, `version`, `policySha256`). Obtain it
from the authenticated loopback `GET /execute-candidate` on the candidate
runner. It does not itself confer access. Do not put a profile in issue input or
producer output. Unknown, unavailable or mismatched identities are rejected;
there is no expanded pool or profile fallback. Lightweight keeps its existing
per-process 256 MiB virtual memory cap and other limits.

A versioned profile and the current runner fingerprint are checked before
dispatch, on receipt recovery, and before PR publication. The fingerprint
covers the runner executable and the Bash, Python, Bubblewrap and prlimit
binaries, not the entire host image. The request digest binds the candidate,
command and runner identity; the runtime fingerprint and resolved command
digest are persisted with the exact candidate test receipt. Upgrade the
worker and dedicated runner together. Old producer bindings, candidate-test
receipts and their approvals are not migrated or reused: start a newly
authorized and reviewed Run, or reconcile an uncertain prior PR without
resubmitting it. Keep expanded pools disabled; revoking a grant blocks reuse
and publication.

The non-runnable Build v1 definition is in
`crates/script-runner/src/build-profile-v1.json`. It records the #80 local
isolated trial at `/tmp/autofactum-profile80.wj3dTC/build.log`: 1 CPU,
768 MiB RAM, zero swap, 96 tasks, 8 GiB per-process address space, 512 MiB
work tmpfs, 16 MiB shared memory, and a 140 s inner deadline. The single observed
offline install/format/lint/typecheck/test/build run peaked at 571,129,856
bytes and 45 tasks, with no OOM; it used Node 24.24.0 and npm 11.21.3, **not**
the Node 22 line pinned by CI. The JSON records the trial image ID, driver and
lockfile digests, and Node distribution pin (GNU tar of the installation's
`.` with `--sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -cf -`).
These pins describe the measured trial, not a deployed or approved toolchain.
Build stays denied until effective controls, dependency provisioning and
cleanup are enforced and tested. Browser has no runnable policy. The #80
deployment canary, rendered browser interaction, and reviewed live proof
remain outstanding.

### Offline Build v1 control probe (#90 enforcement)

By default this operator-only probe runs fixed diagnostic code. With a local
cache seed it can also run the exact pinned frontend trial below. It does not listen for requests, issue receipts, or enable a
profile. Use a disposable Linux cgroup-v2 environment with the exact trial
image already present in the local Docker daemon. The operator needs existing
daemon access; do not change host privileges or grant that access to a task.
No image pulls, network traffic from the probe, credentials, repository
worktrees, or daemon sockets belong in the container.

First run the daemon-free regression fixtures:

```sh
python3 scripts/test-preflight-build.py
```

For the live control probe, use a trusted checkout and an operator-owned,
disposable copy of the pinned Node distribution. Keep that copy immutable
for the duration of the probe; a bind mount is read-only inside the container,
not against changes from the host.

```sh
d=$(mktemp -d /tmp/autofactum-build-tool-fixture.XXXXXX)
trap 'find "$d" -depth -delete' EXIT
cp -a /path/to/trusted/pinned-node-distribution/. "$d"
python3 scripts/preflight-build.py "$d"
```

The host checks container configuration before launch and after exit. Inside
the pinned image the fixture checks cgroup-v2 CPU, RAM, swap and task limits,
soft and hard process limits, bounded tmpfs and shared memory, effective
read-only mounts, unprivileged identity, capabilities, seccomp, no new
privileges, loopback-only networking, and the pinned distribution and
Node/npm versions. It repeats control and toolchain checks before success and
requires no OOM events. The host serializes invocations per operator, bounds
combined output and attach time, and requires clean exit and confirmed
container removal. Container runtime logging is disabled; the probe retains
no stdout/stderr payload. The only writable test state is disposable.

Fail closed on missing controls, drift, or failed cleanup. If the probe reports
uncertain cleanup, or is interrupted and leaves a `pending` marker in
`/tmp/autofactum-build-preflight-<uid>/`, inspect the local daemon for the exact
disposable container name `autofactum-build-preflight-<uid>` before any retry.
Confirm ownership (including the recorded container ID when present) before
removing a leftover container, confirm its absence,
then remove the marker with no probe active. Do not remove a container of
unknown provenance or use this procedure on live state.

### Offline exact frontend trial (#90)

Use the same disposable tool distribution copy and preloaded image as above.
Supply the parent of a trusted local npm `content-v2` cache (no online
provisioning is performed by the probe):

```sh
python3 scripts/preflight-build.py "$d" --cache-seed /path/to/local/content-v2-parent
```

This runs only the frontend tree
`ae85b944310098ebf7fc47397926c491c1ebe3d6` from commit
`98d2d994caba880f1405b0e05a02039a0061e45c`. It reads Git objects, not the
worktree or index, and mounts a private read-only copy without Git metadata.
The probe rejects lockfile drift and copies only SHA-512-verified objects
named by that lockfile into a fresh read-only cache. Missing required objects
fail before launch; absent optional platform objects are left for the
pinned npm install and suite to validate. npm gets no registry config,
cache index, host home, credentials or network. The original cache is not
mounted. Supply a trusted, stable seed; never take one from candidate input.

The runner hashes the read-only snapshot and scoped cache before and after
execution. Only the disposable working copy, package installation, logs
and outputs are writable. It runs clean offline `npm ci`, then the same
format, lint, typecheck, test and build scripts as CI. It checks the working
copy against the snapshot before execution and rechecks tracked file bytes
and modes afterward. This is a trial of one trusted tree, not an interface
for untrusted jobs; a writable workspace is not a guarantee against
transient edits by scripts. Per-step diagnostics are bounded in scratch
and are not relayed. By default no build artifact is exported. The probe
returns a bounded resource summary only after effective checks, clean exit,
descendant termination, and container deletion. The host deletes the private
source and cache copies.

CI uses the Node 22 line (not an exact patch pin). To compare the locally
pinned Node 22.22.0 / npm 10.9.4 distribution under **the same** image and
limits, replace `"$d"` with a fresh fixture copy of that distribution and
add `--compare-node22`. This is a separate compatibility trial, not a
change to Build v1 or CI; CI itself uses a different environment and npm
invocation.

Local reproduction reused `/tmp/autofactum-profile80.wj3dTC/lock-cache`
(274 verified distinct objects, 42,001,624 bytes; 27 absent optional objects).
The deterministic source and cache tar digests were respectively
`585687e967d682cdca7afd7955a2027b27d9b814f5b770f8b36748aa238ad100` and
`8df6fa8c48f4ca72f502e811b80108cf9ab2e09e91dbe842b721a1221e7020b5`.
Node 24.24.0 / npm 11.21.3 passed all six steps: 19.1 s attach time,
538,619,904 bytes peak memory, 47 peak tasks, 190 throttled periods,
zero OOM events, and confirmed container cleanup. The earlier trial's
571,129,856 bytes / 45 tasks were from the original driver, not this rerun.
Using the Node 22 distribution without the explicit comparison switch
failed the Node 24 pin. With `--compare-node22`, default Node 22 passed
install, formatting, lint and typecheck, then Vitest failed with
`WebAssembly.instantiate(): Out of memory: Cannot allocate Wasm memory for new instance`.
It did not reach the build step or produce passing evidence. In a separate
trial, adding `--node22-inline-wasm-checks` to `--compare-node22` passed
all six steps: 21.6 s attach time, 507,985,920 bytes peak memory, 47 peak
tasks, 214 throttled periods, zero OOM events, and confirmed cleanup.
That switch sets `NODE_OPTIONS=--disable-wasm-trap-handler`, which makes V8
emit inline Wasm bounds checks rather than use trap-handler-based checks.
It does not change the sandbox limits, Build v1 pins, or CI. This shows
Node 22 is feasible with a reviewed runtime configuration; it is not a
pass for stock CI's runtime settings.

Passing is evidence for this exact tree and fixture only. No scheduler,
runner profile, receipt, deployment, or approval is changed. A rendered
browser interaction with the browser sandbox intact and the live #80
canary remain outstanding. Build and Browser remain denied, Lightweight
remains unchanged, and live intake stays off.


### Offline Build-to-Browser handoff (#90 task 3.1)

With the same pinned Node 24 fixture, image, and cache, run:

```sh
python3 scripts/preflight-build.py "$d" --cache-seed /path/to/local/content-v2-parent --verify-browser-artifact
```

This option is intentionally unavailable for Node 22 comparisons. It adds no
mount or network access to Build and does not launch a browser. The offline
suite sends only length-framed, hashed regular files under `dist/` over the
existing bounded attach stream. The probe requires a nonempty `index.html`
and rejects malformed frames, symlinks, hard links, special files, unsafe
paths, duplicates, file/directory conflicts, and excess size: at most 128
files, 1 MiB per file and 1.5 MiB total within the existing 2 MiB attach cap.
Package diagnostics stay in Build scratch. Nothing is extracted as an archive.

Only after a passing suite, post-run control checks, clean exit and confirmed
container removal does the host materialize the verified bytes in a private
temporary slot. Its canonical read-only manifest binds the exact commit,
tree, policy, image, probe, command, toolchain, source, cache and lockfile to
every relative filename, byte count and SHA-256. The one-use consumer scope
verifies the complete file set, types, modes and contents against the original
in-memory manifest before and after use. Its output is a manifest digest and
counts, not a durable artifact or approval. The snapshot is deleted on exit,
including on verification or consumer failure. Treat the operator's private
scratch and same-UID processes as trusted; Unix read-only mode is not a
defense against the owner changing files.

Local result: all six offline Build steps passed in 18.9 s attach time
(572,313,600 bytes peak memory, 47 peak tasks, 186 throttled periods, zero
OOM events). The handoff verified 3 files / 295,537 bytes, manifest
`68fb7ff02811de6eb7da2a282b0e665bc5c51560989590e52db4209be23f6f51`,
and confirmed container and snapshot cleanup. A separate disposable
readiness probe under the same image and controls received `EPERM` creating
user/PID/network namespaces, consistent with the earlier Chromium "No
usable sandbox" diagnostic. No Chromium interaction was attempted in this
run. The rendered trial below adds the actual Browser consumer; neither trial enables
a Factory profile.

#### Operator Docker adapter for a verified candidate (#90 / #80)

`scripts/preflight-candidate-docker.py` is an operator-local, Docker-only
adapter, not a deployed runner or a profile grant. From a trusted checkout,
review and pin the adapter's own profile identity:

```sh
python3 scripts/preflight-candidate-docker.py profile browser  # or build
python3 scripts/preflight-candidate-docker.py run browser \
  --profile-sha256 "$reviewed_profile_digest" \
  --receipt /private/staging/slot/published/receipt.json \
  --receipt-sha256 "$verified_receipt_digest" \
  --node-distribution "$d" --cache-seed /path/to/local/content-v2-parent
```

Use the exact `published/receipt.json` associated with the trusted Rust
`VerifiedCandidate`; obtain the receipt digest from
`VerifiedCandidate::docker_preflight_receipt_sha256()` on the verified
handle (for example immediately after staging verification or retrieval).
Do **not** compute the pin by hashing whatever receipt is currently on disk,
or accept paths or pins from issue input or producer output. This change
adds no live exporter. The operator, staging store, Docker daemon, local
configuration and same-UID processes are trusted; the digest is a binding,
not an authentication or authorization mechanism. Keep all host inputs
immutable during the run. The adapter profiles are not interchangeable with
Factory grant profiles, even when their names match.

The adapter checks the base and candidate refs and Git objects before and
after Docker, accepts only a nonempty frontend-only change, and copies only
bounded, regular frontend blobs into private scratch. The package manifest,
dependency lock and Node distribution must match the trial pins. Candidate
code still executes *inside* the isolated build; this is not a general test
for arbitrary repositories, dependencies, or back-end changes. The selected
profile fixes the suite, image, mounts, and Browser configuration. The local
Docker socket is used by the operator launcher only. Browser runs only
after Build succeeds and its container is removed; it receives only the
verified dist bind. No native fallback, remote Docker context, or image pull
is offered. The same pending-marker recovery procedure applies.

Only after success and cleanup does stdout receive one JSON preflight record
with Run/repository/node/base/batch/tree lineage, receipt and profile digests,
the tested frontend tree, Build identities and bounded metrics, and the
Browser manifest/probe identities if selected. Keep the record private. It
does not contain screenshots, raw logs, source bytes or approval, and it
does not create a Factory test receipt, unlock a grant, or permit publishing.
A failed preflight emits no success record.

Daemon-free tests and disposable verified-candidate reproduction:

```sh
python3 scripts/test-preflight-build.py
python3 scripts/test-preflight-candidate-docker.py
AUTOFACTUM_PREFLIGHT_NODE="$d" AUTOFACTUM_PREFLIGHT_CACHE=/path/to/local/content-v2-parent \
  cargo test --locked -p autofactum-worker --lib verified_candidate_docker_preflight -- --ignored --nocapture
```

Local reproduction staged and retrieved a synthetic frontend edit through
`ArtifactStagingStore`, then passed both adapter profiles on the identical
candidate tree `d6743839be522622a936f6a7542ef12c4c8801d0`. All six offline
Build steps passed; the Browser run verified the dist manifest
`2d9d67d92dd6e1b0bd120ee094b8fd2ed64cd8103ba83cd5f8f597b93549462b`
and completed rendered navigation in sandboxed Chromium 145. This was a
local fixture, not the reviewed #80 live canary.

#### Offline scheduler-to-operator Docker handoff

The offline Rust API (`autofactum_worker::offline_docker`) can reserve and
recover an exact attempt using a freshly staged or retrieved
`VerifiedCandidate`. It is intentionally not registered with live Harness
intake, workflow dispatch, or PR publication. It cannot return a Factory
`CandidateTestReceipt`; the existing Lightweight runner and approval gates
are unchanged. The one-shot worker command below is the only binary entry
point for this handoff. Build and Browser are separate, explicit **offline
adapter** profiles and remain denied by production admission. Browser includes its own
fresh Build and does not reuse a previous Build receipt.

1. As a trusted offline caller, select the profile, a fresh non-nil UUID,
   the pinned blueprint digest and the exact test node. Use
   `OfflineDockerGrant::describe(&candidate, task)` to serialize a proposed
   grant for operator review. The proposal is not authority. The operator
   independently verifies the choice, Run/repository/source node, inspected
   base, batch and tree. Never source those parameters from issue text or
   producer output.
2. In a new canonical 0700 slot under a trusted private parent, the operator
   installs the approved JSON as `grant.json` (0600, regular single-link
   file; make it durable before dispatch). Reserve just one slot per grant
   UUID. The offline scheduler and operator are trusted local processes of
   the same account. They use a persistent local filesystem with atomic
   no-clobber writes and directory fsync; candidates and producers must have
   no access to the spool or staging directories. Expose them only to the
   trusted offline reconciler and operator, not to the normal worker service,
   candidate runner or producers. The scheduler calls
   `OfflineDockerScheduler::open(slot)?.reconcile(&candidate, task)`. This
   publishes only a bounded `request.json`, with no executable, host paths
   or user-supplied limits.
3. The Docker-capable **operator process only** supplies trusted local paths:

   ```sh
   python3 scripts/run-offline-candidate-docker.py \
     --slot /absolute/private/slot \
     --receipt /absolute/staging/path/published/receipt.json \
     --node-distribution "$d" --cache-seed /path/to/local/content-v2-parent
   ```

   The operator command rechecks the current grant and request, local profile
   policy, and exact receipt before atomically claiming the attempt. It checks
   staged Git lineage and frontend tree, rechecks authorization before each
   Docker stage and before publishing the result, and uses the same pinned
   Docker controls and cleanup as the preflight. No native fallback, pulls,
   Docker socket for the worker, network service, or raw stdout result.
4. Reconcile again (including after process restart). A passing result
   requires the original claim, grant, exact candidate, adapter profile,
   pinned toolchain/command/probes and stage-specific evidence; the scheduler
   persists `receipt.json` with the raw result digest. On every reuse it
   validates the original private records and rechecks the current grant and
   staging objects. This is offline test evidence only, never an approval.

A missing result after claim means **running or interrupted**, never success
and never automatic redispatch. A failed adapter writes a private failed
record only if authorization remains current; uncertain cleanup still requires
operator inspection of Docker's pending marker. For rollback, remove the
grant to deny pending work and reuse, and quarantine the whole slot. Revocation
is checked at handoff boundaries, not a way to kill an already running bounded
container. After confirming cleanup, any new attempt needs a fresh grant and
slot. Never delete a claim to retry. Do not restore revoked grants. Results
are operator-private, not signed: a compromised operator account, same-UID
process, staging directory, trusted script, or Docker daemon is outside this
boundary. The digest detects drift; it does not replace access control.

Disposable end-to-end reproduction (uses synthetic candidate and pinned local
images, never a live Factory Run):

```sh
python3 scripts/test-preflight-build.py
python3 scripts/test-preflight-candidate-docker.py
cargo test --locked -p autofactum-worker --lib offline_scheduler
AUTOFACTUM_PREFLIGHT_NODE="$d" AUTOFACTUM_PREFLIGHT_CACHE=/path/to/local/content-v2-parent \
  cargo test --locked -p autofactum-worker --lib offline_scheduler_real_docker -- --ignored --nocapture
```

#### Pinned Rust and SQL candidate validation (operator only)

Run Rust validation from the exact candidate checkout using the pinned
operator workflow:

```sh
scripts/preflight-rust.py run --repository "$PWD" --commit "$(git rev-parse HEAD)"
```

For SQL validation, run the launcher **from a separate operator-controlled
checkout at an independently reviewed full commit ID**. Do not run the
candidate's copy of the launcher or let the candidate select the trusted
checkout, pin, policy, suite or fixtures. The operator must control the
checkout and its Git metadata outside the candidate producer's write access:

```sh
"$trusted/scripts/preflight-sql.py" run --trusted-commit "$trusted_commit" \
  --repository "$candidate" --commit "$candidate_commit"
```

Both validators require the locally installed pinned image IDs and complete
Rust toolchain. Containers have no network or Docker socket, a read-only root,
no capabilities, no new privileges, zero swap, and measured CPU, memory and
PID limits. SQL verifies the exact extracted candidate Git tree (paths, file
modes and blob IDs) and lock/toolchain files, and the separately pinned trusted
checkout. Only the candidate's migration SQL is mounted into the trusted
offline Cargo build. Candidate Rust, manifests, fixtures and Git history are
not executed or mounted by the SQL validator; Rust checking is separate.

The disposable PostgreSQL 17 sidecar runs the fresh-schema and rollback
fixtures and upgrades a populated database. The populated fixture reruns the
full SQLx migrator on that **same** database and compares complete migration
history and the seeded rows before and after the rerun. A zero exit and
resource metrics are insufficient: the trusted test runner must report
positive fresh, populated-upgrade, same-database-repeat and rollback results.
Only fixed diagnostics are reported on denial; raw runner and database logs
are not returned or persisted by Docker. The validator requires SQLx test
databases to be gone and verifies removal of both containers and the socket
volume. A pass is local evidence only; it does not create a Factory receipt,
approve publication, migrate the live database or grant a runner capability.
A timeout, capped-output failure or uncertain cleanup blocks publication and
requires operator investigation rather than automatic redispatch.

#### Durable scheduler completion with the normal worker binary (offline only)

The normal executable has a one-shot operator mode, disabled unless the CLI
flag is explicitly supplied. Run it only in an isolated environment against an
already-migrated disposable PostgreSQL database, **not** the live Factory
database. Do not give this process a Docker socket, runner token, GitHub or
Discord credentials, or mount its private paths into the usual services:

```sh
AUTOFACUM_CANDIDATE_ROOT=/absolute/private/candidate-root \
  autofactum-worker --reconcile-isolated-docker RUN_UUID /absolute/private/slot GRANT_UUID build
```

Use exactly one Run and slot per invocation, with explicit `build` or
`browser`. The pinned blueprint must declare both
`autofactum.dev/candidate-test: <test-node>` and
`autofactum.dev/isolated-docker-test: "v1"` and contain only the producer and
its direct read-only test. The marker does not confer authority: the normal
worker skips the marked blueprint, and the one-shot mode requires a Running
Run with an already-succeeded producer, its exact durable producer intake
binding, the existing private candidate grant under `grants/<RUN_UUID>.json`
and repository allowlist, and the exact operator `grant.json` in the slot.
Use the disposable test fixtures below to prepare this state. This mode does
not import Runs, run the producer or workflow script, migrate the database,
offer an alternative runner, transition the Run to success, or open review,
publication or approval. Image grants are rejected by the text-only profiles;
the separate offline capture profile below requires one exact image grant.

The scheduler stages the exact authorized candidate and reserves the
database intake binding before publishing the private handoff request.
While the operator is waiting, running, or interrupted before writing a
result, the SQL node stays pending and the slot is never redispatched.
A matching failed result cannot produce a receipt. A passing result is
schema-checked and commits node output and the separate offline receipt in
the existing database transaction. A crash before SQL claim can recover the
already-persisted result; a SQL claim left running without atomic completion
is held for investigation, not rerun. Recovery of a succeeded node checks
current grants, staged objects, profile, original handoff files, output,
schema, and the database receipt. Missing files are not recreated on
successful-node recovery. The offline receipt is not accepted by the
Lightweight runner or by the publication route.

#### One-command offline orchestration

Once the isolated Run, producer binding, and operator-reviewed slot are
already provisioned as above, run the coordinator from a trusted checkout.
It does not create either grant. Point `DATABASE_URL` at the already-migrated
disposable PostgreSQL instance over TCP, then run:

```sh
/usr/bin/python3 -I scripts/coordinate-offline-candidate-docker.py \
  --worker "$PWD/target/debug/autofactum-worker" \
  --candidate-root /absolute/private/candidate-root \
  --run RUN_UUID --slot /absolute/private/slot --grant GRANT_UUID --profile build \
  --node-distribution "$d" --cache-seed /absolute/local/content-v2-parent
```

Use `browser` only with its matching grant; this runs its own fresh Build.
The coordinator runs the compiled worker to reserve the request, uses the
worker's verified staging key to locate the receipt, invokes the existing
Docker-only adapter once, then reconciles through the worker again. Linux
and `libseccomp.so.2` are required: the worker subprocess inherits no Docker
descriptors or credentials and is denied Unix socket creation, including
access to the local Docker socket even under the same operator account.
The operator adapter does not receive `DATABASE_URL`.

Only an exact durable worker pass returns exit 0. A pending worker exit 0,
an adapter exit 0 without a verified result, or an unrecognized response
does not count. Each worker invocation is capped at 60 seconds and the
adapter invocation at 360 seconds (the tighter stage limits still apply).
There is no indefinite polling or waiting on another process's claim.
The coordinator atomically installs `coordinator-dispatch.json` before
launch; the adapter's claim is still the execution authority. An existing
dispatch marker or claim is never retried. Restart can verify or reconcile
an already durable result, but cannot repeat an uncertain dispatch. On
interruption or timeout, quarantine unresolved attempts; inspect the
Docker pending marker and confirm cleanup as above. Do not delete either
marker to retry. A new attempt needs separately reviewed authorization
and a fresh slot after cleanup. Nothing here enables live intake, browser
fallback, Run completion, or publication.

Use only a disposable PostgreSQL database with permission to create test
databases. Set `DATABASE_URL` to that instance after it is ready. Use the
same trusted local npm cache and an operator-owned disposable copy of the
exact pinned Node tree under `/tmp/autofactum-build-tool-fixture.*` for the
operator test. Verify the full normalized tar digest, including directory
modes; matching the Node and npm binaries alone is not enough. The pinned
Node 24.24.0 tree used here has a `0775` top-level directory; preserve it
when copying rather than normalizing it to `0755`:

```sh
cargo build --locked --offline -p autofactum-worker
cargo test --locked --offline -p autofactum-worker --lib artifact_scheduler
export AUTOFACTUM_TEST_WORKER_BINARY="$PWD/target/debug/autofactum-worker"
cargo test --locked --offline -p autofactum-worker --lib artifact_scheduler_isolated_docker_binary_restart -- --ignored --nocapture
python3 scripts/test-coordinate-offline-candidate-docker.py
cargo test --locked --offline -p autofactum-worker --lib artifact_scheduler_isolated_docker_coordinator_denials -- --ignored --nocapture
AUTOFACTUM_PREFLIGHT_NODE="$d" AUTOFACTUM_PREFLIGHT_CACHE=/path/to/local/content-v2-parent \
  cargo test --locked --offline -p autofactum-worker --lib artifact_scheduler_isolated_docker_coordinator_real -- --ignored --nocapture
```

This proves test-node completion for isolated synthetic Build and Browser
Runs, not deployment of expanded runner profiles or the live #80 canary.

#### Automatic private screenshot for the offline Browser test (#80 / #90)

Choose `browser-evidence` instead of `browser` in both the operator-reviewed
`OfflineDockerGrant` and the one-command coordinator. Before producer intake,
authorize exactly `"reviewArtifactNames": ["review.png"]` in the private Run grant.
Provision the existing private evidence and OCR settings
(`AUTOFACUM_CANDIDATE_EVIDENCE_ROOT`, `AUTOFACUM_EVIDENCE_TESSERACT`, and
`AUTOFACUM_EVIDENCE_TESSDATA`); only the socket-denied worker receives them.
Use a separate private slot outside all Git worktrees, staging, the candidate
root and the evidence root. Do not place it in a served directory or mount it
into either container. The live manual intake sidecar is neither read nor
created on this path.

The pinned capture profile adds one 960×640 PNG after the Browser asserts
the Automation navigation on the exact Build dist manifest. The PNG is capped
at 512 KiB and returned only over the bounded private Docker attach pipe
(Docker logging remains disabled). The operator installs `review.png` without
replacement, mode 0600, after both containers are gone and the inputs are
reverified. It writes only the name, media type, length and digest in the
private JSON result. The screenshot is bound via that result to the exact
request, candidate, Git tree, Build manifest and Browser probe. The worker
checks the private file and its digest, decodes it, and applies the existing
raw-byte, image metadata and OCR secret policy before issuing any passing
receipt. The offline receipt records only screenshot metadata and the
result binding; workflow node output stays `{"status":"passed"}`.

Reconciliation rechecks grants and rescans the original PNG, including after
success. Missing, changed, malformed, unsafe or unscannable evidence never
yields a pass, and a claimed attempt is never redispatched. Treat a screenshot
without a verified receipt as unvalidated quarantine; do not preview or
share it. Protect and retain the whole slot for verification, then apply
private retention. The image is not inserted into Git, the live review
store, workflow output, PR metadata, or logs. There is no new retrieval,
approval or publication path.

With the same disposable fixtures, exercise real Docker capture and separate
OCR denial/recovery using the test scanner:

```sh
cargo test --locked --offline -p autofactum-worker --lib artifact_scheduler_isolated_docker_browser_evidence -- --ignored --nocapture
```

#### Same-Run Docker Browser Evidence to manual PR review (#80)

Use this disabled-by-default route only on a disposable, explicitly reviewed
Run. On its pinned workflow, set `autofactum.dev/candidate-test: test` and
`autofactum.dev/docker-review-test: v1`; do not use the offline-only marker.
The three nodes are one normal `openclaw.a2a` producer, its single read-only
candidate test node, and its sole direct `github.pull-request` dependent with
`approval: {policy: manual}`. The test schema must accept
`{"status":"passed"}`. The Docker profile owns the commands; the worker
never dispatches this test node's script or calls a native/Lightweight runner.

Use the existing private candidate and evidence roots and OCR configuration.
Before the producer is eligible, install its ordinary private Run grant with
the exact reviewed repository, base and paths, plus:

```json
{
  "reviewArtifactNames": ["review.png"],
  "dockerReview": {
    "slot": "/absolute/private/empty-slot",
    "grantId": "<non-nil UUID>"
  }
}
```

Keep the slot outside the repository, candidate and evidence roots. Omit
`allowDockerReviewHandoff`; neither a destination Run nor a manual intake
sidecar is used. Let the normal worker dispatch the producer and persist its
output and grant binding. With the same private configuration, use the
existing operator coordinator arguments above plus
`--docker-review --profile browser-evidence --describe`. It prints an exact
slot grant proposal derived from that producer result without claiming the
test or writing to the slot. Review the proposed candidate and profile,
then install the reviewed JSON at `<slot>/grant.json` atomically, mode
0600, without replacement. Run the same command without `--describe` to
dispatch one Docker attempt. Both steps invoke the socket-denied worker;
only the operator adapter has Docker access.

Instead of the manual dispatch command, a trusted operator can explicitly
arm one selected review with the same private environment and trusted paths:

```sh
/usr/bin/python3 -I scripts/auto-dispatch-docker-review.py \
  --worker "$PWD/target/debug/autofactum-worker" \
  --candidate-root /absolute/private/candidate-root \
  --run RUN_UUID --slot /absolute/private/empty-slot --grant GRANT_UUID \
  --node-distribution "$d" --cache-seed /absolute/local/content-v2-parent \
  --wait-seconds 120
```

Nothing starts this process by default. It watches only the selected Run,
slot and grant ID, with Browser Evidence fixed; it does not discover Runs,
read an issue as configuration, or write either grant. The Run grant and the
separately reviewed exact slot grant must both be current. Before the
coordinator is called, the socket-denied worker validates both against the
pinned workflow, producer binding, candidate and profile. It may stage the
candidate and reserve the exact test request, but cannot launch Docker.
The existing coordinator rechecks eligibility before installing its
no-replacement dispatch marker and invoking the adapter. Only the trusted
operator process can exercise Docker authority.

Readiness probes are two seconds apart and bounded by `--wait-seconds`
(0–300; zero makes one readiness probe). An in-flight worker probe has
its separate 60-second cap; the wait setting does not limit a Docker
attempt. Denials before dispatch may wait for exact grants but never pick
another profile, candidate, slot or Run. Denial at coordinator entry stops
that invocation. If a claim or dispatch marker exists, restart may only
reconcile a verified result; a missing, denied or unresolved result does
not trigger another launch. Keep markers for investigation. Revocation
prevents the next eligibility or result check; it is not a kill switch
for a Docker attempt already dispatched. No approvals are created or
decided by the operator process.

The ordinary worker requests the exact manual PR approval only after
successful Docker reconciliation. The approval binds the tested candidate,
profile, durable Docker proof and screenshot digest. The worker rechecks
the current Run grant, exact slot grant/profile, candidate, receipt and
original OCR-scanned PNG on recovery and before publication. Keep the whole
private slot until the PR and private evidence record are reconciled. A
missing or changed binding does not permit replacing the PNG, rerunning
Docker, switching profiles, or recreating the Run. A lost GitHub
acknowledgement remains read-only on restart. No new reviewer or merge
authority is conferred.

Verify with a disposable TCP PostgreSQL database, the pinned Docker
images, Node distribution and npm cache above, the freshly built worker,
and real local Tesseract with English data:

```sh
cargo test --locked --offline -p autofactum-worker --lib artifact_scheduler_same_run_docker_review -- --ignored --nocapture
```

The test uses normal producer dispatch with a loopback A2A peer and a
loopback GitHub provider; it does not exercise production intake or
credentials.

#### Disposable Docker deployment rehearsal (#87)

The disabled-by-default Docker rehearsal exposes the pending review only on
the certificate listener, for the selected Run's manual `pr` node. Use the
disposable reviewer certificate and trust only the disposable CA. On the
ordinary read listener, find the pending action digest in `/v1/approvals`;
Run status remains visible there, but protected producer/test output and
diagnostics are not returned.

1. On the certificate listener, make an exact
   `GET /v1/runs/RUN/approvals/pr/review/ACTION_SHA256` (no query string).
   Review the complete `diff` as plain text, compare `baseSha` and `treeSha`,
   check the passing test profile and receipt, and decode
   `png.contentBase64` to view the original scanned PNG. Compare its digest
   to `png.sha256`. Treat all candidate content as untrusted data.
2. On the same certificate listener, POST to `/v1/runs/RUN/approvals/pr`
   with `Content-Type: application/json` and
   `{"decision":"approve","action_sha256":"ACTION_SHA256","inspection_id":"INSPECTION_ID"}`.
   Use `reject` instead of `approve` to reject the same inspected action.
   Never send an actor in the request. Only the certificate principal can
   decide. HTTP 204 records the decision; the worker alone can continue.
3. The inspection ID is single-use, expires after five minutes, and is
   invalidated by a newer inspection or API restart. The API rechecks the
   exact pending approval row, Run and slot grants, test proof, tree and PNG
   before deciding. If the POST is denied or its result is uncertain, check
   the Run before inspecting again. Do not retry an old receipt. The
   receipt proves this payload was issued to the certificate principal,
   not that a human read it.

The HTTPS response is private/no-store; do not log it, forward it to another
service, or store it in a shared workspace. The API reads disposable
candidate and evidence data through read-only mounts. The worker credential
mount is separate and unavailable to the review API. This fixture does not
install production ingress, a reviewer enrollment/revocation workflow, or a
review UI for the pre-publication payload.

From a trusted Linux amd64 Docker/cgroup-v2 operator checkout, preload the
pinned Build/Browser, Nginx and PostgreSQL images and a trusted Debian
Bookworm API/worker base with `git`, `tesseract-ocr` and
`tesseract-ocr-eng` already installed. Tag this base `autofactum-docker-review-runtime:local` or set
`AUTOFACTUM_REHEARSAL_WORKER_RUNTIME` to its local image reference.
Preparing those inputs is separate; the rehearsal builds with networking
disabled and does not pull service images. Then run:

```sh
AUTOFACTUM_PREFLIGHT_NODE=/tmp/trusted-disposable-node-copy \
AUTOFACTUM_PREFLIGHT_CACHE=/absolute/local/npm-content-cache \
AUTOFACUM_EVIDENCE_TESSERACT=/usr/bin/tesseract \
AUTOFACUM_EVIDENCE_TESSDATA=/usr/share/tesseract-ocr/5/tessdata \
  scripts/rehearse-docker-review.sh
```

The pinned Build/Browser images, Node distribution, npm cache and private
operator lock requirements above still apply. The host coordinator needs
real English Tesseract on its own trusted runtime. The rehearsal builds fresh
API and worker binaries from the current checkout (requires the offline
Cargo cache and `strip`), and packages them using the separate Compose file
and Dockerfile. It builds Factory Floor from the checkout with lockfile-scoped
cached dependencies (no registry or package lifecycle scripts), then packages
the UI alongside the API. The rehearsal also needs OpenSSL, Python 3 and the
NSS shared libraries (`libnss3.so` and `libsmime3.so`) on the host.
It creates a unique Compose project, loopback-only HTTPS read and mTLS
decision endpoints and a loopback-only TCP PostgreSQL endpoint, with random
DB credentials and mode-0700 disposable roots. It does not use the
default Compose stack or a host/production database. The API sees only
the published evidence subtree through read-only binds. The worker has
private writable mounts and no Docker socket. The API, continuous worker, worker CLI and HTTPS
ingress check effective cgroup-v2 limits (1 CPU, 512 MiB RAM, zero swap, 128 tasks), read-only root,
64 MiB restricted tmpfs, seccomp, no capabilities and no new privileges.

The containerized worker starts without CLI arguments and runs its normal
polling loop. It fetches a pinned workflow and a ready issue through the real
GitHub HTTP clients against a simulated API, creates the Run without a SQL
Run seed, and acknowledges that issue once. The test reads the imported Run
over the real API, verifies no producer dispatch without its private Run
grant, installs the grant, and waits for the worker to persist the A2A
producer result. A2A and GitHub are fixture-only: a non-default worker build
relays its container loopback to fixed Unix sockets in a private read-only
bind. The worker has no default route or Docker socket.

Only the trusted host operator can start the pinned offline Build and
Browser containers. The fixture obtains the grant proposal from the
containerized worker CLI and arms the automatic operator process before
installing the exact slot grant; it does not invoke the manual coordinator
CLI. Missing or revoked Run/slot grants and a mismatched profile produce no
test request, dispatch marker, claim, receipt, approval, or PR write. After
grant installation the automatic path uses the coordinator and the
containerized CLI rechecks the result with real OCR. Restarting the operator
process and later replacing the worker container preserve the original
dispatch and claim files. Daemon-free coordinator tests additionally cover
revocation between readiness and dispatch and a restart after interruption
before an adapter claim. The fixture stages an Automation-page description
change in a throwaway Git repository and checks that English OCR sees the
exact change in the final screenshot. The continuous worker does not fall
back to a script runner or request PR approval before verified Docker
evidence. The ordinary HTTPS read listener cannot forward decisions, and the
fixture API's TCP router has no write routes. A separate mTLS listener verifies
the disposable CA and allows only the issued reviewer serial 02. Ingress
strips caller headers and asserts `canary-reviewer` over a Unix socket mounted
only into the API and ingress (read-only at ingress). Reviewer private keys
stay in host scratch. The socket accepts only the selected Run's `pr` node,
rejects body-supplied actors, and uses the real pending-digest transaction;
only the continuous worker advances the Run. The fixture verifies that
anonymous, untrusted and ungranted certificates, spoofed actors, wrong
routes, direct TCP POST and stale digest attempts leave the exact manual
approval pending, with no decision event or simulated PR write. The certificate principal must first retrieve the private exact diff,
tree, passing profile/receipt and PNG. Both decisions revalidate current
proof and grants; the fixture exercises revoked-grant denials and an exact
approval that records one decision. Replay is denied.

The mock accepts one exact PR but returns a broken acknowledgement and
withholds readback. The test stops the worker before private publication,
then replaces its container and enables readback. The restarted worker
reconciles without another issue acknowledgment, A2A dispatch, Docker
attempt, or GitHub write sequence. Exactly one Run and its matching private
evidence proceed to review. The companion same-Run test above still covers
changed and revoked grants, profile and receipt tampering, and PNG drift.
A disposable Nginx ingress read listener forwards the review bearer without
logging or caching; the API has no published TCP port. The verifier trusts only the
temporary CA for its HTTPS request and confirms that the default trust store
rejects that certificate. The API serves the ordinary Run, and a synthetic
Run/repository ACL authorizes its exact catalog and digest-matched PNG over
HTTPS. The API uses its real stored App credential and exact PR reader
against a fixture-only in-container loopback GitHub exchange, seeded from the
worker's reconciled PR. A wrong repository, expired or missing grant,
anonymous request, stale URL or changed live head must produce an empty
private/no-store 404, including after successful reads; removing the matching
ACL must immediately deny the same URLs. The verifier also checks the Run,
persisted events, synthetic PR and service logs for private image/credential
leaks. No default deployment settings or production gate are changed.

A separate pinned Chromium container reaches only the ingress over a
dedicated internal network (no default route, Docker socket, API or
database mount). Chromium first rejects the untrusted certificate, then uses
an NSS database containing only the disposable CA as an added trust anchor.
No browser certificate or sandbox bypass is used; the test checks Chromium's
PID namespace and seccomp-BPF sandbox status. It opens the real Operations
Run detail over HTTPS, enters synthetic scoped review bearers through the
UI, verifies that a foreign repository grant is denied, and clicks to render
the exact screenshot. The decoded image must display and its blob bytes must
match the worker's evidence digest. The UI's normal recheck must hide the
catalog and image and invalidate the old blob URL when the simulated head
changes and when the matching ACL is removed. The test checks request scope,
private/no-store responses, and absence of tokens or image bytes in browser
navigation, ordinary requests, DOM and web storage. Only the private preview
holds its catalog and temporary blob while unlocked.

The fixture uses a synthetic App key, not a GitHub installation; the mock
checks JWT shape and token request scope, not GitHub-side authentication or
permissions. Automation settings, installation metadata and review ACLs
are seeded in the disposable database; the rehearsal does not exercise
installation setup, a real A2A peer, real reviewer identity or credential
delivery, Discord/revision/merge flows, production ingress/trust, or a crash
during candidate execution. No production operator supervision, credential
provisioning, grant-delivery mechanism, or quarantine alerts are installed
or validated by this rehearsal. The restart specifically covers an accepted PR
with a lost acknowledgment, not every remote failure or multi-worker race.
The offline candidate Browser exercise is separate from the deployed
reviewer Browser exercise. The live #80 canary and production checks remain
activation prerequisites; the rehearsal does not activate any workflows. The script checks that the named project
has no remaining containers, networks, volumes or project images
before deleting the private root. If cleanup is uncertain, inspect the named
project and pending marker before disposing of anything.

#### Earlier cross-Run operator screenshot fixture (#80 / #90)

This separately gated fixture is not the same-Run canary path.

Use only with an isolated offline Browser Evidence Run and a separately
authorized destination Run in the same disposable database. Before binding
the destination producer, authorize exactly `"reviewArtifactNames":
["review.png"]` and `"allowDockerReviewHandoff": true` in its private Run
grant. This flag defaults to false and is not a workflow input. A flagged
grant cannot use a manual version 1 image upload. The source grant and
offline slot are not changed to export evidence.

After the source has a durable passing Browser Evidence receipt and both
producer outputs are persisted, the operator authorized for **both** Runs
can install this mode-0600 reference at the destination's existing
`intake/<destination UUID>.json` (atomically, outside Git and runner mounts).
It is the explicit authorization to share exactly this capture from these
grants to this destination; do not copy the PNG or the offline test receipt.

```json
{
  "version": 2,
  "runId": "<destination UUID>",
  "implementationNode": "implement",
  "implementationOutputSha256": "<persisted producer output digest; same in both Runs>",
  "dockerHandoff": {
    "sourceRunId": "<offline source UUID>",
    "sourceCandidateRoot": "<absolute canonical private candidate root>",
    "sourceSlot": "<absolute canonical private offline slot>",
    "sourceDockerGrantId": "<grantId in the source slot grant>",
    "sourceGrantBindingSha256": "<source producer intake digest>",
    "sourceTestReceiptSha256": "<digest of the source SQL test receipt JSON>",
    "destinationGrantBindingSha256": "<destination producer intake digest>",
    "repository": "<exact authorized owner/repository>",
    "baseSha": "<exact inspected commit>",
    "treeSha": "<verified offline candidate tree>",
    "screenshotSha256": "<exact screenshot digest in the source receipt>"
  }
}
```

Use the producer-node rows in `candidate_test_intakes` for the two grant
binding digests (hex of `intake_sha256`), not the test-node row. JSON digests
use the worker's normal serialization of the persisted JSON value (compact
JSON with sorted object keys), not the bytes of a slot file or PostgreSQL's
formatted JSON output. Use only the existing private evidence root and
trusted OCR; do not grant workflow, service, or reviewer access to the
offline slot. The destination uses the reference only in memory, verifying
the source grant, exact slot grant, existing successful receipt, tree and
PNG and scanning the screenshot under both policies. It independently
stages the same base and tree and must pass its own authenticated candidate
test. The reference is pinned in the destination's durable test intake.
Changes or revocation before PR completion block reuse and restart, with no
fallback to the manual upload, another source, or another test profile.
Preserve the reference and slot through recovery. This does not change the
manual approval or exact GitHub readback gate. Once published, existing
destination reviewer access and retention govern the private attachment;
source revocation is not a retroactive withdrawal of a completed handoff.

The disposable integration test exercises this operator intake with real
Docker capture, an authenticated loopback test runner, a simulated OCR
scanner, and a loopback GitHub adapter. It checks mismatched bindings,
revocation, stale approval, lost GitHub acknowledgement and exact PR
readback. Run with the same compiled worker, disposable PostgreSQL 17,
pinned Docker images, Node distribution and offline cache as above:

```sh
cargo test --locked --offline -p autofactum-worker --lib artifact_scheduler_docker_capture_to_private_review_and_exact_pr -- --ignored --nocapture
```

No live intake, deployment, reviewer identity, revision, or merge authority
is enabled by this check. The reviewed live #80 canary is separate.

#### Opt-in rendered Browser trial

On an already-provisioned, approved disposable **Linux amd64** runner, use
the same trusted Node 24 copy and npm cache as above:

```sh
python3 scripts/test-preflight-build.py
python3 scripts/preflight-build.py "$d" --cache-seed /path/to/local/content-v2-parent --render-browser
```

This requires the exact Build image and the exact locally preloaded
Playwright v1.58.2 Noble image ID
`sha256:35524db2ea7f14c0c4a6a5639fb8b6996144e873b1b9ac0ccbba3577c382a40d`.
The ID pins the image's full Chromium and Node binaries; tags are not used
and the probe cannot pull. No Playwright npm package, browser download,
backend service, or live credentials are needed. The runner needs the
existing local Docker Unix socket, non-root operator access, cgroup v2
(CPU, memory, swap, PID and peak telemetry), private IPC/PID/cgroup and
network namespaces, and Docker support for non-recursive read-only binds.
Only Browser uses scripts/browser-seccomp.json, a modified copy of
[Moby v28.2.2 default.json](https://github.com/moby/moby/blob/v28.2.2/profiles/seccomp/default.json)
(Apache 2.0, scripts/browser-seccomp.LICENSE). The last six allow rules add
unshare for USER or USER+PID+NET, clone with SIGCHLD for USER, USER+PID+NET
or PID, and chroot for Chromium's inner filesystem sandbox. Kernel capability
checks still apply. No setns exception, added capabilities, privileged mode,
daemon changes or disabled Chromium sandbox. The launcher pins the policy
digest and checks Docker's effective configuration. Review and re-pin the
baseline when updating Docker; refuse an incompatible kernel or host LSM.

Browser starts only after Build passes and its container is confirmed
removed. It receives only the one-use read-only `dist` bind (no source,
cache, tool or daemon-socket mounts). Before serving, it verifies the exact
Build manifest and complete mounted file set and serves verified bytes
from memory on sandbox-local IPv4 loopback. The test requires Chromium's
own `chrome://sandbox` report to show PID namespaces and Seccomp-BPF
sandboxing. From a rendered Operations page it hit-tests and clicks
Automation with Chromium input, then requires the same-document route
change, Automation heading and active navigation state. The fixed
loopback API fixtures are not a live backend test. Chromium is controlled
via an inherited pipe, not a listening debugging port.

The **trial envelope**, not an approved Browser profile, is 2 CPU, 1 GiB
RAM, zero swap, 192 tasks, 2 TiB per-process virtual address space, 1,024
open files, 64 MiB per file, no core files, 256 MiB work tmpfs and 128 MiB
shared memory. One operator lock covers both stages. The Browser deadline
is 60 s plus 5 s kill grace inside, with a 72 s attach cap and 4 KiB attach
output cap. The probe requires clean exit, no OOM, confirmed descendant
termination and removal of both containers and the disposable snapshot.
It reports bounded peaks, Chromium version and probe/image/manifest
identities only on success. For interrupted or uncertain cleanup, use the
Build pending-marker procedure above; both stages use the same locked name.

**Local Docker proof:** the offline Node 24 build and rendered Chromium 145
navigation passed on Docker 28.2.2 with the Browser-specific policy. This
is operator preflight, not a scheduler grant or live #80 canary. Lightweight
is unchanged; expanded profile dispatch and production intake remain off.

#### Opt-in native Browser adapter (Bubblewrap)

On a trusted, already-provisioned Linux amd64 disposable runner with operator
UID/GID 1000:1000, choose the native backend explicitly instead of
`--render-browser`:

```sh
python3 scripts/test-preflight-build.py
python3 scripts/preflight-build.py "$d" --cache-seed /path/to/local/content-v2-parent \
  --render-browser-native /path/to/trusted/chromium-1248
```

Build still uses the exact pinned, locally available Docker image and runs all
six offline steps. The native stage uses the verified Build Node binary and a
local Chromium 1248 distribution pinned by its full canonical GNU tar SHA-256
(`6a2297d015a72696156d22a91d4eb03610d68d2504b4286d88954188d494a1a0`, archive flags
`--sort=name --mtime=@0 --owner=0 --group=0 --numeric-owner -C <dir> -cf - .`).
Use trusted, immutable operator copies; the command does not install, download,
or accept an alternate digest. Neither a prebuilt `dist` nor the historical
staged browser smoke is an input. The existing Build provenance, exact file
verification and Automation route assertions apply unchanged.

The default native mode needs a running systemd **user** manager with
delegated CPU, memory, swap and PID controllers and peak telemetry in the
standard cgroup v2 `app.slice`. To use the system manager instead, append
`--native-system-manager` only if the operator already has noninteractive
authorization to create and stop the bounded transient unit. That mode
explicitly requests the same non-root UID/GID and uses `system.slice`.
Both modes need Bubblewrap, mawk and working unprivileged user, mount, PID and
network namespaces, including Chromium's nested sandbox. There is no sudo,
interactive authorization, fallback, LSM override, or `--no-sandbox` path. The native trial trusts the runner OS, kernel, systemd
and root-owned system libraries/binaries/fonts (read-only Linux runtime binds,
not a pinned container image). It mounts no host home, credentials, worktree,
cache, daemon socket or service state inside Bubblewrap. The probe checks
actual cgroup and process limits, the private loopback-only network, immutable
mounts, tmpfs sizes, no new privileges, and Chromium's PID and seccomp
sandbox attestation. It does not claim an outer Docker-style seccomp filter.

The resource envelope and attach caps above apply, including the 192-task
ceiling and 200% CPU quota. The transient service starts the probe with affinity
to up to two CPUs from the operator's current affinity mask; the isolated probe
verifies the effective mask before and after rendering. Native Chromium uses
renderer-process and raster-thread limits without changing its sandbox or
rendered assertions. The service enforces the 60 s deadline, 5 s stop timeout
and control-group termination. The native driver has a 45 s watchdog with a 2 s
kill grace, leaving time for the probe to report whether `pids.events` recorded
a rejected task. A PID-limit event denies the trial even if the driver exits
successfully. The probe emits fixed diagnostics, not raw browser logs; if it
is stopped before it can report, inspect the selected manager's journal. Mounts live in the disposable namespace; no service
configuration is installed. The same lock serializes Build and native Browser.
If `native-pending` remains in the private Build preflight directory, verify
the named service is absent from the recorded manager and its cgroup gone before removing the
marker. Never clear it to bypass uncertain cleanup. The reported backend,
toolchain, probe and Build manifest identities describe a local trial only,
not a Factory grant or durable receipt. The live #80 canary and reviewed proof
remain separate, and intake stays off.

**Local native-adapter verification:** the six-step Build and exact snapshot
verification passed (3 files, 295,537 bytes; manifest
`68fb7ff02811de6eb7da2a282b0e665bc5c51560989590e52db4209be23f6f51`).
The native user-manager trial failed closed before Chromium: the local
user service lacks the effective CPU controller. The explicit system-manager
trial was denied; a noninteractive authority check reported that interactive
authentication would be required. Both paths left no disposable unit, cgroup,
container, scratch, or pending marker. Neither trial is a rendered pass. Complete the exact native trial on an approved runner with all the
required controllers and authorization, without changing this host.
