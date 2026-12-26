# Task 2.3 receipt binding evidence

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
