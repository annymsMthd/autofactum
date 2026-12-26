# Tasks

## 1. Persist the workflow-source role

- [x] 1.1 Add an additive migration and storage records for a Factory-owned workflow-source App connection and role-bound setup states; verify migration apply/rollback fixtures preserve existing target and merge connections without copying credentials.
- [x] 1.2 Add role-specific repository methods, uniqueness constraints, identity/key-digest separation checks, and cache-invalidating record equality; verify storage tests reject cross-Factory access, same-identity reuse, and setup-state replay or role mismatch.

## 2. Create least-privilege source setup

- [x] 2.1 Add a workflow-source setup manifest and callback flow that requests only contents-read and metadata-read permissions with a distinct secret suffix/path; verify adapter tests assert the exact manifest, role binding, repository selection, and sanitized error behavior.
- [x] 2.2 Implement a stored workflow-source credential provider that requests the same permission subset and validates the issued token permission map and repository allowlist; verify unit tests accept exact read-only scope and reject broader permissions, uncovered repositories, missing installations, rotation, and target-provider fallback.
- [x] 2.3 Extend authorized setup/health APIs and Factory Floor UI with separate workflow-source, target-publication, and merge status; verify API/UI tests expose readiness and repository coverage while excluding tokens, private keys, setup secrets, and secret paths.

## 3. Enforce worker role separation

- [x] 3.1 Split worker harness dependencies so workflow commit resolution and bundle reads require the source provider type while issue intake, comments, artifact publication, and pull-request writes require the target provider type; verify compile-time fixtures and worker tests exercise each assigned role.
- [x] 3.2 Add tick/startup readiness checks for source repository coverage, target repository coverage, distinct App identity/key digest, and exact source permissions before `ready_issues`; verify integration tests prove every unsafe or missing source state performs zero target issue queries, comments, Run creation, and Run advancement.
- [x] 3.3 Preserve exact-commit bundle loading, referenced-file capture, blueprint digesting, and pinned-Run replay through the source reader; verify tests show a moved source ref cannot change an existing Run and that all workflow file requests use the source role.
- [x] 3.4 Wire separate source and target providers through standard and isolated-PR-only worker startup while leaving the merge provider unchanged; verify restart tests reload both connections, invalidate rotated caches, and remain fail-closed until all role checks pass.

## 4. Operational verification and documentation

- [x] 4.1 Document separate App permissions, repository selections, secret/state locations at a non-sensitive level, readiness errors, rollout ordering, and rollback behavior; verify every documented command and UI step against a disposable Factory.
- [x] 4.2 Run focused adapter, storage, API/UI, worker, and disposable-PostgreSQL acceptance tests plus workspace formatting, strict Clippy, full tests, and strict OpenSpec validation; record evidence that a source-role write and arbitrary-repository read are denied while target PR publication remains gated and no merge path is added.
  - Evidence (2026-12-26): the complete disposable-PostgreSQL workspace suite, formatting, strict Clippy, frontend lint/test/build (15 tests), and strict OpenSpec validation passed. Adapter, API, UI, and worker regressions prove the source role rejects broader installation permissions before token issuance or repository selection and repositories outside its allowlist; content-addressed candidates keep crash/concurrent reconnects from mixing App metadata and keys, and every signing read is bound to the selected digest on cold, warm, and refresh paths; API/UI readiness rejects uncovered or colliding roles and returns a reconnectable sanitized invalid state after database-only restore; the worker remains stable but performs zero intake or Run effects without source credentials; rejected automation saves do not widen either role; the source type exposes no write API; target publication approval gates and the separately credentialed merge path remain unchanged. A disposable exact-image rehearsal migrated the prior image from 22 to 23, replaced the database from the pre-migration backup, restored the exact prior image, and verified `/ready`, migration count 22, and preserved marker data.

## Workflow follow-up

- Obtain explicit OpenSpec approval before starting implementation.
- After implementation review and green CI, use the guarded local deployment procedure while Factory intake is idle.
- Configure the read-only source App only through an owner-authorized private Factory Floor session; do not widen the target App to the workflow repository.
- Re-run the #107 preflight and existing human approval before the single authorized PR-only Factory Run.
