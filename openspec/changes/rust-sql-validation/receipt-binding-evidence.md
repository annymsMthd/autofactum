# Task 2.3 receipt binding evidence

The original evidence below covers legacy LightweightV1 only and did not establish mixed receipt acceptance. The separate mixed proof follows.

This is sanitized acceptance evidence for task 2.3. It does not authorize a
live Factory Run or publication.

The existing durable candidate scheduler persists a successful validation and
its receipt in one storage transaction. The receipt is not a transferable pass:

- `CandidateReceipt` binds the authorized Run, producer node, repository, base
  commit, candidate tree, and prepared batch.
- `DurableTest` additionally binds the trusted intake digest, validated output,
  runner profile, exact test request/command, runtime, and test node.
- Recovery reloads the pinned Run and blueprint, repeats current authorization
  and prepared-tree checks, verifies the reserved intake and stored output, and
  accepts only an exact receipt match. A changed Run, revoked policy, changed
  base/tree, profile drift, command drift, runtime drift, missing receipt, or
  forged receipt is denied before publication.
- A node claimed before completion has no durable success receipt. Restart does
  not redispatch it automatically; it remains blocked for operator
  investigation. Failed validation records only the bounded safe error and no
  success receipt.

The SQLx regressions
`artifact_scheduler_restart_reuses_exact_receipt_without_legacy_fallback` and
`artifact_scheduler_rejects_forged_lineage_and_interrupted_test` exercise the
exact-match recovery path, Run/grant mismatch, policy revocation, base and
staged-tree drift, profile and command tampering, missing-receipt denial, forged
lineage, and an interrupted claimed test with zero redispatch. The separate
`artifact_scheduler_failed_validation_cannot_publish_success` regression proves
that a failed validator cannot leave a publishable receipt.

## Mixed operator path (RustSqlV1)

This is the existing **two-node, offline-only** operator route, not the normal
worker's Build runner or a PR publisher. Use a pinned workflow with
`autofactum.dev/candidate-test: test`,
`autofactum.dev/isolated-docker-test: v1` and
`autofactum.dev/candidate-validation: rust-sql-v1`. The operator's private
source grant must explicitly select `validation: rust-sql-v1` and the
`CandidateProfile::RustSql.identity()` descriptor (name `rust-sql-v1`,
version 1, policy SHA from the runner catalog, not from workflow input).
The operator must already have a Run in Running state, an exact successful
producer output, and bound producer intake. This route never creates those,
dispatches a producer, or falls back to a workflow script. The standard worker
does not advance these blueprints. Neither this descriptor nor Build is admitted
by the ordinary script runner.

Use an empty mode-0700 slot outside the candidate root and source Git checkout,
a fresh non-nil operator grant ID, and a separate clean trusted SQL checkout at
the commit pinned in `rust-sql-handoff-v1.json`. Provision the checked-in local
Docker images, Rust toolchain and offline dependency cache before preparation.
The operator adapter checks the trusted checkout, driver bytes, profile, suite,
commands, images and toolchain before using them. Images are selected by ID;
there are no pulls. Run the worker as the existing offline coordinator does:
with minimal environment, database TCP only, and Unix socket access denied.
For grant description, run the coordinator with `--describe`:

```sh
python3 -I scripts/coordinate-offline-candidate-docker.py \
  --worker ABSOLUTE_WORKER --candidate-root ABSOLUTE_CANDIDATE_ROOT \
  --slot ABSOLUTE_SLOT --run RUN_UUID --grant GRANT_UUID \
  --profile rust-sql-v1 --trusted-checkout ABSOLUTE_TRUSTED_CHECKOUT --describe
```

Review the exact proposal and, only if approved, write it as private
(mode 0600) `grant.json` in that slot. The proposal alone does not authorize
execution. Then run the same command without `--describe`.

The adapter uses the verified staged Git refs to create one synthetic commit
with the exact candidate tree and a message tied to the Run-specific staging
receipt and operator grant. Rust runs fmt, offline locked Clippy, and offline
locked workspace tests; SQL separately runs independently trusted fresh,
populated upgrade, same-database repeat, and rollback fixtures. No candidate
Rust runs in the SQL fixture container. Both validators must finish and verify
cleanup before a pass can be written. The worker accepts only the exact expected
synthetic commit and tree and both pinned result descriptors, including commands,
suite digests, fixture checks and bounded resource results.

The single durable candidate-test receipt binds the current intake and output,
the exact handoff (Run, grant, blueprint, producer/test identities, base and tree
via the request), and the hash of the complete private result containing both
profiles and checks. Retain its private slot with the attempt. Reconciliation
re-stages or reopens the exact candidate, checks current source and slot grants,
rechecks both proofs and compares the private and database receipts and test
output. A pass alone neither advances the Run nor authorizes a PR.

Do not delete a coordinator/adapter claim to retry. Missing result or receipt,
an interrupted SQL claim, revoked grants, or mismatched evidence never produces
a new pass. Quarantine the slot and any unresolved isolated resources; examine
the disposable `autofactum-rust-*` / `autofactum-sql-*` containers and socket
volumes, identify the failed attempt before removing only its resources, and
verify container/volume removal. A new approved Run and slot are required for
another attempt. Never point a validator at a live database.

### Disposable fixture notes

The first mixed rehearsal added migration `0099`. Independent SQL fixtures
passed, but the locked Rust suite rejected it: two existing storage tests
require the embedded migration sequence to be exactly 1–22. The coordinator
failed closed; this is not mixed acceptance evidence. The success fixture
instead edits migration 22 only in the disposable candidate (adds a PostgreSQL
function comment) and adds a Rust binary. This does not endorse rewriting
previously deployed migrations. No production migration or test assertions were
changed.

### Verified mixed acceptance

- `artifact_scheduler_rust_sql_v1_real_and_restart` passed using the built
  worker binary, real coordinator and adapter, independently pinned checkout,
  preloaded Docker validator/PostgreSQL images, and a separate disposable
  PostgreSQL database for scheduler state. No live Run or provider was used.
- Both validators reported synthetic commit
  `3404176a57fef93ea225175a13f26c913a419d6a`, tree
  `a86b94e20bb56f6f5974861e5d883a716636654e`, and matching history
  bundle SHA-256 `164bc35913bda423aad8359dfd2383207be05da293414ab2404f934115263ed1`.
  The result matched the two versioned profile, suite and command pins in
  `rust-sql-handoff-v1.json`.
- Rust fmt, offline locked Clippy, and locked workspace tests passed
  (377.405s, 6,166,183,936 validator peak bytes, 15 peak validator PIDs,
  zero OOM kills). SQL fresh, populated upgrade, same-database repeat and
  rollback passed using the independently trusted fixtures (86.682s,
  1,576,570,880 validator peak bytes, 15 peak validator PIDs, zero OOM kills).
  The SQL validator observed only its disposable bootstrap database remaining
  before teardown. No rehearsal containers or validator socket volumes remained.
- A new coordinator/worker process recovered the same database receipt.
  Wrong-profile reconciliation, cross-Run result replay, command drift and
  source grant revocation were denied. A matching claim without a result
  produced neither an automatic dispatch nor a successful test receipt.
- Local regressions: 38 scheduler tests and 62 Python tests passed;
  formatting, worker Clippy and whitespace checks passed. The mixed route
  remains offline-only; production workflow/PR rehearsal and reviewed delivery
  remain tasks 3.1 and 3.2.
