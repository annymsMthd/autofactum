# Autofactum: implementation and roadmap gaps
2026-12-23 · [Glossary](GLOSSARY.md) · [Reviewed main](https://github.com/annymsMthd/autofactum/tree/b542110a435dd7fd8ec51f7fd0b323e8be2a82c6)
Static review of contracts, migrations, implementation and open issues, not a runtime certification. “Gap” means the full target was not evidenced in the reviewed paths. Proposed sequencing below does not change GitHub.

## Start now: use the Factory at every milestone

Before waiting for any new architecture, use the [existing issue-to-PR process](DOGFOOD.md) for [#9](https://github.com/annymsMthd/autofactum/issues/9) under [bootstrap #10](https://github.com/annymsMthd/autofactum/issues/10). First candidate: a reviewed, bounded Autofactum documentation or test addition that can be delivered as a new text file. Admit only the reviewed child issue, not a roadmap epic. Retain exact-output and PR-head approvals.

Prioritize #80 alongside that run. Use the Factory for investigation and planning even when it cannot safely generate a patch. Complete only blocked portions externally, record why, and prove the fix on a subsequent real change requiring a targeted edit and screenshot.

For every milestone below, capture issue → Run → PR evidence, what the Factory performed, any outside intervention and its cause, and the next capability to exercise. Distinguish assisted delivery from end-to-end delivery. Track the share of eligible changes reaching PR without outside implementation; exclude required reviews from intervention counts. Use each new capability on the next suitable Autofactum issue.

## Architecture sequencing

[Roadmap #37](https://github.com/annymsMthd/autofactum/issues/37) puts Git discovery next. Keep that goal, but establish Factory ownership first. Otherwise a repository selector, credential lookup or cache key designed for one Factory can accidentally become installation-wide. Define the Worker isolation contract in parallel with discovery, before running untrusted Steps.

## What to keep, extend or add

1. **Factory ownership — new prerequisite outside #37.** [Line tables](../crates/storage/migrations/0017_production_lines.sql) have stable IDs but no Factory owner. Discord source tenant identity is not business tenancy. Create a default Factory for existing data; scope membership, lines, integrations, Runs, queues, storage, events and budgets. Deny unowned access. Shared Catalog imports should copy pinned definitions only, with explicit local rebinding. This is separate from #37's Git catalog.

2. **Definition and deployment — keep persistence, refactor configuration.** [ADR 0007](adr/0007-production-line-persistence.md) and [storage](../crates/storage/src/production_lines.rs) cover optimistic drafts and immutable publication (#71). [Factory Floor shell](../frontend/src/App.tsx) (#79) is navigation, not the designer. #37 already calls for moving legacy Automation settings under line Deployments. Preserve existing destinations, disable ambiguous mappings, prevent double triggers, and record effective bindings at Run start. Keep credentials out of versioned definitions.

3. **Orchestration — contract ahead of runtime.** [ADR 0004](adr/0004-production-line-contract.md) and [contract tests](../crates/workflow-schema/tests/production_line_contract.rs) define typed nodes, work sets, review and completion (#40). [Runtime](../crates/runtime/src/lib.rs) still exposes fixture scheduling and OpenClaw node execution. Do not treat the Epic Delivery fixture as a working line. #37 covers Git resolution and Stations; add child-line invocation, dynamic result aggregation, cancellation, depth limits and parent/child provenance. Keep bounded dispatch rather than adding arbitrary cycles. Define a compatibility path for existing Blueprints; do not rename them in place.

4. **Workers and isolation — new execution requirements.** The [worker](../crates/worker/src/lib.rs) and [threat model](../THREAT-MODEL.md) are starting points, not proof of a distributed sandbox fleet. Require authenticated enrollment, capability matching, expiring leases, stale-worker rejection, externally enforced permissions and independently scoped workspaces. Evaluate sandbox providers against filesystem, network, credential and resource isolation; no provider chosen yet.

5. **Agents and plugins — extend existing interfaces.** [Model providers](../crates/model-provider/src/lib.rs) and [node contracts](../crates/workflow-schema/src/node_contracts.rs) provide integration points. A registry alone is not a plugin lifecycle. Add versioned manifests, permission checks and designer/runtime compatibility. Exercise LiteLLM Gateway as a supported provider, including alias resolution, usage reporting and errors. Enforce fresh Step contexts, profile selection, deterministic execution, escalation limits and budget reservation across concurrent children.

6. **Artifacts — extend [#80](https://github.com/annymsMthd/autofactum/issues/80), not replace it.** Patch and screenshot support addresses a concrete blocked implementation path. Keep its revision, path and secret checks. Add Factory-scoped object references, schema versions, lineage, retention and bounded retrieval separately. Test that a large log stays out of prompts, a moved tag cannot change replay, and foreign references fail even with a known ID.

7. **Approval and recovery — generalize a proven pattern.** [Approval ADR](adr/0005-provider-neutral-human-approval-attestations.md), [merge ADR](adr/0006-exact-head-github-merge-execution.md) and [merge worker](../crates/worker/src/github_merge_worker.rs) distinguish approval from execution and reconcile uncertain merges. Extend this to side-effecting Steps. Persist checkpoints, attempts and receipts. Changed evidence invalidates affected approvals. Human rejection routes to rework; exhausted repair routes to intervention. No general human coding queue.

8. **Supervision and improvement — partial contract, broader scope needed.** #37 defines post-Station audit, exact-head PR review and one replay on original inputs after merge. Preserve the one-cycle limit per Station per Run. Add independent stall detection, Auditor health checks, Incidents, separate Recovery Policy, baseline evaluations and weighted objectives subject to hard constraints. Optimize opt-in does not override #37's mandatory reviews. Any change to that rule needs explicit policy review, not an optimizer decision.

## Proposed delivery order and exit tests

1. **Factory boundary.** Backfill a single-Factory fixture without losing history. Two Factories with overlapping names cannot list, fetch, mutate or execute each other's resources, including via background jobs. Verify migration and rollback on a copy.
2. **Safe execution foundation.** Discover Git Workflows per Factory. Resolve moving refs to exact commits. Schedule one deterministic and one agent Step on separate Workers. Refuse insufficient isolation, verify shared files but fresh context, and stop a concurrent budget overrun before dispatch. Exercise the plugin contract with LiteLLM. Continue #80 in parallel.
3. **First usable line.** Bind and trigger a published line once, run a Station, store typed evidence, review it and resume after a restart without repeating an external effect. Show version, revision, cost and evidence in Factory Floor. Migrate Automation only after parity checks.
4. **Proposal-to-proof reference case.** Generate a variable set of tickets, invoke child lines, fail one, repair and replay just that branch. Join only eligible results. Create and run end-to-end tests against the original proposal; block completion on missing evidence. Verify accessibility and responsive operation through the full flow.
5. **Governed improvement and reuse.** Inject a stall and an unhealthy Auditor. Verify alerting, bounded recovery and Propose-only default. In an opted-in test Factory reject a cheaper change that violates quality constraints and roll back a regression. Import a Catalog version into another Factory without sharing secrets or silently adopting updates.

## Open design questions

- Which authenticated principals may administer an Installation versus one Factory? How are existing operators assigned during migration?
- Can child invocations detach, and how should partial success, cancellation and shared budgets propagate?
- Which artifacts may outlive a Run, and what retention is necessary for reproducible replay?
- Which sandbox and plugin trust models meet the isolation tests? Keep implementation choices separate from product requirements.
