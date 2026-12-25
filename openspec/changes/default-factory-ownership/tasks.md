# Tasks

## 1. Ownership schema and migration

- [ ] 1.1 Add a checked-in ownership manifest covering every application table and a schema test that fails on missing or duplicate classifications while reporting `_sqlx_migrations` separately.
- [ ] 1.2 Add the Factory registry and idempotent default-Factory creation; verify clean migrations yield exactly one enabled default and disabled fixture Factories cannot be routed live.
- [ ] 1.3 Implement transactional expand/backfill/validate migration for all classified tables, including narrowly disabling and re-enabling the named immutable update triggers; verify populated approval attestations and line versions preserve content/stable-key hashes and still reject ordinary updates/deletes after migration.
- [ ] 1.4 Make Discord lifecycle the durable Factory-scoped connection registry with a constrained legacy quarantine reason, relax legacy storage without weakening new setup, and backfill every connection-ID source; verify valid interrupted credentials become ready, credential-backed `legacy:bot` is invalid/quarantined, history-only `legacy:bot` is disconnected/quarantined, malformed operational state is quarantined, retained watches survive, and conflicting Factory ownership is rejected.
- [ ] 1.5 Make setup validate modern IDs and atomically update lifecycle/credentials/allowlist; implement idempotent disconnect secret rename/delete recovery around the database transaction and inject failures at each filesystem/database boundary. Verify sanitized listing, correct readiness, malformed setup rejection, and that delivery, watch-attachment, and polling selectors skip older quarantined work before credential access while later healthy approval/watch/merge work advances.
- [ ] 1.6 Replace global singleton and uniqueness constraints with Factory-scoped equivalents and add composite parent constraints; verify direct SQL rejects ownerless, invalid-orphaned, and cross-Factory roots, descendants, and bridge rows atomically.
- [ ] 1.7 Replace automatic migration in ordinary, canary, and Docker-rehearsal API branches and the standard worker with schema-version refusal plus a dedicated operator migration command; verify every service mode leaves schema/SQLx version untouched when pending, starts only after its fixture is separately migrated, and only the explicit command migrates a disposable database.
- [ ] 1.8 Add migration failure fixtures for duplicate defaults, unexpected/disabled immutable triggers, conflicting connection ownership, and inconsistent parent paths; verify the migration fails closed without advancing the SQLx version or leaving partial schema changes.

## 2. Factory-scoped storage and services

- [ ] 2.1 Add typed `FactoryId` resolution for the enabled default and bind storage repositories to it; verify startup rejects absent, ambiguous, disabled, or non-default live scope.
- [ ] 2.2 Scope Blueprint, Run, node, event, approval, provider-operation, work-item, and evidence repository methods to the bound Factory; verify same-Factory behavior remains compatible and known foreign IDs return not-found/conflict without disclosure.
- [ ] 2.3 Scope Production Line draft/version persistence and integration, setup, identity-provenance, Automation, and Discord repositories to the bound Factory; verify existing default-Factory create/list/update/reconcile tests pass and same names can coexist only in disabled test Factories.
- [ ] 2.4 Propagate one startup Factory context through API, workers, schedulers, provider adapters, approval processing, and merge reconciliation; verify all targeted service tests and restart/recovery tests preserve the same Factory.
- [ ] 2.5 Update direct-SQL candidate evidence grant provisioning, revocation, HTTPS rehearsal, and download authorization to require the API repository's resolved Factory on the requested Run and every join; verify default downloads work, overlapping disabled-Factory values cannot match, and a disabled Factory's own complete grant/settings/integration chain is denied through the default-bound API.
- [ ] 2.6 Update operator and migration documentation with the ownership inventory, dedicated migrator, single-live-Factory boundary, startup failure modes, evidence grant SQL, and copy-only scope; verify every documented command works against a disposable fixture.

## 3. Reconciliation and rollback evidence

- [ ] 3.1 Build a synthetic pre-ownership database fixture covering every ownership path and record sanitized baseline counts, stable-key hashes, lineage hashes, migration version, and commit; verify no credential or raw sensitive payload enters evidence.
- [ ] 3.2 Run the candidate migration and reconciliation twice on the populated copy and once on an empty database; verify the second populated run makes no changes and all spec scenarios have named evidence.
- [ ] 3.3 Exercise repository and direct-SQL ownerless, invalid-orphan, mismatched-parent, foreign-Factory historical connection, and second-live-Factory attempts while retaining tombstones and watches after credential deletion; verify each invalid write is rejected, immutable history remains locked, and both Factory partitions remain unchanged.
- [ ] 3.4 Create and verify a pre-migration backup, restore it into a fresh disposable PostgreSQL instance, compare it with the baseline, and run the prior application version's health/storage smoke; retain checksums, timings, cleanup proof, and no live database changes.
- [ ] 3.5 Run the candidate API and workers on the migrated copy and execute storage, approval, provider, merge, evidence, and restart smoke tests; verify legacy external behavior and execution history are preserved.

## 4. Governed delivery

- [ ] 4.1 Admit issue #83 to the Factory when eligible and record the Factory Run, exact commit, supported work, outside intervention, and unsupported privileged migration steps without claiming end-to-end automation.
- [ ] 4.2 Map every `factory-ownership` scenario to test or rehearsal evidence and run strict OpenSpec validation, formatting, lint, unit, integration, migration, and deployment smoke checks; verify all required CI is green on the exact PR head.
- [ ] 4.3 Obtain independent non-author review of the exact head, resolve findings with fresh review after changes, and deliver a PR that links issue #83, the approved OpenSpec change, Factory Run, sanitized evidence, rollback proof, and the explicit no-live-activation boundary.

## Workflow follow-up

- Obtain explicit human approval of this OpenSpec change before starting implementation.
- Archive the change into canonical specs only after issue acceptance and merge.
- Begin the separate Factory access-isolation milestone before enabling a second live Factory.
