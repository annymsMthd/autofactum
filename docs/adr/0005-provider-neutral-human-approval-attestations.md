# ADR 0004: Use provider-neutral, immutable human approval attestations

- Status: Accepted
- Date: 2026-12-22

Human approval is a domain decision rather than a Discord message or GitHub review. A gate persists a canonical subject containing its run, node, policy version, action digest, and, when applicable, repository, pull-request number, and exact expected head SHA. An approval is valid only for the SHA-256 digest of that complete subject.

Adapters authenticate provider events and derive provider identity from that trusted context. Workflow input, issue text, message text, reactions, and caller-supplied identity fields are never identity authority. Provider identities must resolve through deployment-owned links to a human identity. The pull-request author and configured automation or merge identities are ineligible to approve their own action.

Discord is the first chat adapter. Its connection, public key, credential fingerprint, identity links, and allowed guild/channel/thread scope are deployment configuration. Production Line definitions contain only a connection reference and stable destination identifiers; they never contain bot tokens, webhook secrets, or arbitrary credentials. Signed interactions are consumed once and their provider identifiers are retained for audit and replay prevention.

GitHub reviews remain a supported adapter when an eligible identity approves the exact expected head. The adapter records an attestation instead of treating a mutable review count as domain state.

Approval attestations are append-only. A new commit, changed action digest, or changed policy version creates a different subject and cannot reuse an earlier attestation. Mismatches leave the gate waiting and record a non-secret reason.

Merging is a separate executor using a separately configured identity. Immediately before merge it reloads the pull request, required checks, draft state, expected head, and matching attestation. A durable idempotency key and merge receipt ensure retries cannot intentionally execute or advance the run more than once. A completed provider merge is irreversible and remains in audit history even if the application is rolled back.

Discord reaction evidence satisfies a gate only when the worker reads back the active, provider-verified identity link in the same connection and guild, binds the exact provider message to the canonical subject, and transactionally writes one attestation with the gate/run/node transition. For pull-request subjects, live GitHub state and author eligibility are revalidated immediately before that transaction. A provider delivery with an uncertain reserved outcome is never resent automatically. These rules preserve provider neutrality: future chat adapters must produce equivalent authenticated identity evidence and immutable interaction identifiers.
