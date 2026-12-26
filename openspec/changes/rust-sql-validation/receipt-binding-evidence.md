# Task 2.3 receipt binding evidence

Status: legacy LightweightV1 scheduler evidence only; this did not execute RustSqlV1 or establish mixed receipt acceptance. Task 2.3 remains open pending isolated operator-backed mixed proof.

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
