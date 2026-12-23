# Threat Model

## Assets

Source code, issue data, credentials, workflow definitions, approvals, audit history, artifacts, and the integrity/availability of the controller.

## Trust boundaries

- Human/operator to API
- Controller to PostgreSQL
- Controller/worker to provider APIs
- Worker to sandbox
- Sandbox to repositories and model endpoints
- Browser to Factory Floor/API

Repository content, issue text, chat messages, model output, and generated artifacts are untrusted input.

## Principal threats and controls

### Credential theft or misuse

Use a secret broker, short-lived scoped credentials, execution-time resolution, redaction, and per-provider egress policy. Never place secret values in prompts, blueprint files, events, or artifacts.

### Prompt injection and workflow confusion

Treat external text as data, not authority. Machines declare capabilities; policy evaluates capability requests independently of model output. Generated instructions cannot widen permissions or bypass approval.

### Unauthorized side effects

Bind manual approvals to an exact action digest, actor, scope, and expiry. Bind pull-request review gates to the exact current head SHA, ignore stale reviews on older heads, and re-evaluate GitHub state before resuming. Use idempotency keys and provider-side preconditions.

### Sandbox escape or data exfiltration

Run untrusted tools in isolated, disposable sandboxes with minimal mounts, no ambient host credentials, bounded CPU/memory/time, and deny-by-default network egress.

### Blueprint or supply-chain tampering

Store immutable blueprint versions, review changes through source control, pin dependencies and action versions, verify artifact digests, and record provenance.

### Audit deletion or forgery

Append events transactionally, restrict mutation, hash immutable artifacts, back up PostgreSQL, and export signed checkpoints in a later milestone.

### Replay, duplicate work, and stale approval

Use monotonic run state, leases, idempotency keys, action digests, expirations, and optimistic concurrency checks.

### Denial of service and runaway cost

Apply quotas, concurrency limits, timeouts, retry budgets, token/cost budgets, artifact limits, and Stop the Line controls.

## Explicit first-milestone restrictions

Fixture adapters only; no production credentials; no arbitrary network egress; no real pull-request creation; approval gates are simulated and visibly labeled.

### Chat identity substitution and stale reaction approval

Discord display names, message content, workflow fields, and inbound sender metadata are not identity authority. A decision requires provider-fetched immutable user identity, a non-bot/non-system account, and a durable active link scoped to the configured connection and guild. The gate binds one exact message and canonical subject digest, consumes each provider interaction once, and revalidates the live pull-request head and author eligibility before creating an attestation. Revocation, stale heads, self-approval, uncertain delivery receipts, and conflicting state fail closed without resending or advancing the run.

### Merge identity confusion and ambiguous provider outcomes

GitHub merge authority uses a separately configured App and protected private key, never the ordinary automation credential or a human approval identity. Each execution consumes one immutable approval attestation and binds the repository, pull request, and exact head SHA. The worker revalidates the current head, draft state, required checks, pull-request author, active human link, and distinct merge identity immediately before submission. A timeout or crash after submission becomes an uncertain durable state and is reconciled through read-only provider observation; it is never resolved by replaying the irreversible merge request. Historical receipts and reservations survive application rollback because rollback cannot reverse a provider-accepted merge.
