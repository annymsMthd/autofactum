# Architecture

## System context

Autofactum separates durable orchestration from untrusted execution and provider integrations.

- **API / controller** validates requests, creates runs, advances state, and enforces policy.
- **Workers** claim durable tasks, invoke machines, and report typed results.
- **PostgreSQL** is the system of record for blueprints, runs, events, leases, approvals, and artifact metadata. The API applies embedded SQLx migrations under a database lock before serving traffic.
- **Object storage** will hold large immutable artifacts; PostgreSQL stores content hashes and lineage.
- **Factory Floor** reads the API to show run state, approvals, and inspection data.
- **Sandbox adapter** executes untrusted work in an isolated environment such as Strands Box.
- **Provider adapters** map generic SCM, tracker, chat, model, and sandbox capabilities to deployments.

## Core invariants

1. A run is pinned to an immutable blueprint version and input digest.
2. State transitions and their causal events commit atomically.
3. Workers are replaceable; leases expire and work is safe to retry.
4. Side effects use idempotency keys derived from run, node, and attempt.
5. Manual approval records bind an actor, policy, action digest, and expiry. Pull-request review gates instead bind the repository, PR number, and exact expected head SHA; GitHub is the decision surface.
6. Credentials are resolved at execution time and are never embedded in blueprints or events.
7. Every artifact records producers, inputs, and content digest.

## Execution model

A blueprint is a directed graph of typed nodes. The controller schedules runnable nodes after dependencies and policy checks pass. Fan-out creates child executions; join nodes consume a deterministic ordered collection. Failures follow explicit retry and timeout policies. Consequential nodes using manual approval transition to `awaiting_approval` before dispatch. A `github.pull-request` node using `github.pull-request-review` creates its idempotent PR first, persists the exact PR head, and transitions to `waiting_for_pull_request_approval`; the worker resumes it only after GitHub reviews and configured checks satisfy policy for that same head.

The initial Rust workspace keeps contracts separate:

- `domain`: identifiers, run state, events, and invariants.
- `workflow-schema`: blueprint parsing and validation.
- `runtime`: provider-neutral scheduling and machine contracts.
- `api`: controller HTTP entry point.
- `worker`: task execution entry point.

## Walking skeleton

```text
manual proposal
  -> fan-out fixture repository investigations
  -> join structured findings
  -> generate specification
  -> simulated pull-request approval gate
  -> inspection event stream / lineage view
```

The first implementation uses fixture adapters. Provider integrations follow only after restart recovery, idempotency, approval binding, and audit lineage are tested.
