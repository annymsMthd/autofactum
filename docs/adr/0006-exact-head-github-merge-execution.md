# ADR 0006: Execute GitHub merges once against an approved exact head

- Status: Accepted
- Date: 2026-12-23

## Context

A human approval attestation authorizes one canonical subject. It is not authority to merge a different repository, pull request, head commit, action digest, policy, run, or node. GitHub merge is irreversible and its transport outcome can be ambiguous when a worker times out after submission.

The identity used for issue intake and pull-request creation must not implicitly acquire merge authority. Provider errors and responses can contain sensitive or untrusted material and cannot be copied into audit records.

## Decision

`github.merge` is a governed executor. Its immutable binding contains the run and merge node, referenced approval attestation, repository, pull-request number, expected head SHA, required check names, and a deterministic idempotency key.

Immediately before submission, the executor reloads the immutable approve attestation and canonical approval subject, the approver's active provider links, the separately configured merge identity, and live GitHub state. It requires:

- the configured repository and pull-request number;
- the exact persisted expected head SHA;
- an open, non-draft pull request;
- every configured required check to be successful on that head;
- an eligible human approver distinct from the pull-request author; and
- a merge identity distinct from both the author and approver.

The provider request uses GitHub's `sha` merge precondition. The github.merge executor never updates the branch or grants revision authority. A distinct revision executor requires explicit, scoped authorization and an atomic expected-head, fast-forward-only update of the existing PR branch. Autofactum never force-pushes, overrides reviews or checks, or bypasses branch protection.

Before the provider request, PostgreSQL records a unique reservation and transitions it to `submitting`. Only the worker that performs that transition may submit. Autofactum does not assume GitHub supports an idempotency key for this endpoint.

A timeout or restart after `submitting` creates an uncertain outcome. The reservation is never submitted again automatically. Recovery reads the pull request from GitHub. If GitHub confirms that the exact expected head was merged, Autofactum records the merge commit and completes the node once. Otherwise it remains fail closed and requires operator investigation or a new governed run.

Audit records contain only immutable bindings, attestation references, expected and observed heads, allowlisted mismatch reasons, provider request identifiers, merge commit SHAs, and timestamps. Credentials, authorization headers, Discord message content, and raw provider bodies are excluded.

## Consequences

This design chooses safety over automatic liveness after an ambiguous submission. A crash before the provider receives a request can leave a reservation uncertain, but cannot cause a duplicate merge.

The merge GitHub App and protected key have a separate lifecycle from the ordinary GitHub connection. Revoking or disconnecting that identity prevents future merges without deleting historical receipts.

The schema change is additive. Older application images ignore the new connection and execution fields. Rollback must preserve attestations and merge receipts, and cannot undo a merge already confirmed by GitHub.
