## Context
Keep the published graph acyclic. A Revision is a new attempt of a designated upstream Station in the same Run, not a free-form backward edge. Initially support a single linear path to the Gate; reject ambiguous paths at publication.

## Decisions
Pin reviewer policy, positive revision limit, target and affected path at publish. Bind review to Factory, Run, Gate attempt, repository, PR, head, candidate evidence and policy. Verify reviewer identity and independence from implementation through trusted records, not display names. Re-read current state before transition. One blocking decision closes that review round; aggregate findings in one review. Approval requires all required reviews and no unresolved blockers.

Post findings with location where applicable, impact and correction criteria in a GitHub request-changes review. If native review is unavailable use a linked comment plus a separately authenticated decision receipt, never a magic phrase. Never impersonate another GitHub user. Persist delivery intent and reconcile uncertain publication before dispatch. Treat all feedback as untrusted data.

Atomically consume a verified decision and reserve a unique revision attempt. Serialize against merge authorization. Recheck the expected head before updating the same branch; stop for reconciliation on drift. Retain prior history, invalidate dependent receipts and rerun affected validation and review. Failed delivery, exhausted budget or conflicting state blocks merge and surfaces an operator action. Do not repeat unrelated external side effects.

## Rollout
Disabled unless configured. Exercise a disposable PR before adoption; preserve ADRs 0005/0006 and human-only Gates. A coordinator's delegated merge discretion does not count as a GitHub approval or human attestation.

## Revision authority and merge races
Only a distinct revision executor with explicit permission for the repository, PR, branch and reviewed head may append a direct child via atomic expected-head comparison. A pre-read alone is insufficient. Deny unsupported providers and protected writes. ADR 0006 merge credentials confer no revision permission.
Serialize by repository and PR across Runs. Under the same durable lock, invalidate pre-submit reservations before dispatch and fence merge submission throughout revision. Recheck ownership before mutation. A submitting or uncertain merge freezes both actions across restarts. Reconcile under ADR 0006; an open PR alone cannot exclude a late merge. Never resubmit an uncertain merge.
