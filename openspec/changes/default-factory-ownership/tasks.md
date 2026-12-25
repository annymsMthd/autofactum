# Tasks

## 1. Ownership schema and migration

- [ ] 1.1 Add a checked-in ownership manifest covering every application table and a schema test that fails on missing or duplicate classifications while reporting `_sqlx_migrations` separately.
- [ ] 1.2 Add the Factory registry and idempotent default-Factory creation; verify clean migrations yield exactly one enabled default and disabled fixture Factories cannot be routed live.
- [ ] 1.3 Implement transactional expand/backfill/validate migration for all classified tables; verify a populated all-path fixture preserves row counts, stable-key digests, foreign keys, event ordering, attempts, approvals, external-effect receipts, disconnected lifecycle tombstones, and standalone reaction watches without Run or gate parents.
- [ ] 1.4 Replace global singleton and uniqueness constraints with Factory-scoped equivalents and add composite parent constraints; verify direct SQL rejects ownerless, orphaned, and cross-Factory roots, descendants, and bridge rows atomically.
- [ ] 1.5 Replace API and standard-worker automatic migration with schema-version refusal plus a dedicated operator migration command; verify both services leave schema and SQLx version untouched when ownership migration is pending and only the explicit command migrates a disposable database.
- [ ] 1.6 Add migration failure fixtures for duplicate defaults and inconsistent parent paths; verify the migration fails closed without advancing the SQLx version or leaving partial schema changes.

## 2. Factory-scoped storage and services

- [ ] 2.1 Add typed `FactoryId` resolution for the enabled default and bind storage repositories to it; verify startup rejects absent, ambiguous, disabled, or non-default live scope.
- [ ] 2.2 Scope Blueprint, Run, node, event, approval, provider-operation, work-item, and evidence repository methods to the bound Factory; verify same-Factory behavior remains compatible and known foreign IDs return not-found/conflict without disclosure.
- [ ] 2.3 Scope Production Line draft/version persistence and integration, setup, identity-provenance, Automation, and Discord repositories to the bound Factory; verify existing default-Factory create/list/update/reconcile tests pass and same names can coexist only in disabled test Factories.
- [ ] 2.4 Propagate one startup Factory context through API, workers, schedulers, provider adapters, approval processing, and merge reconciliation; verify all targeted service tests and restart/recovery tests preserve the same Factory.
- [ ] 2.5 Update direct-SQL candidate evidence grant provisioning, revocation, HTTPS rehearsal, and download authorization joins to use one Factory; verify default-Factory downloads still work and a disabled Factory with overlapping repository/token data cannot satisfy or make the join ambiguous.
- [ ] 2.6 Update operator and migration documentation with the ownership inventory, dedicated migrator, single-live-Factory boundary, startup failure modes, evidence grant SQL, and copy-only scope; verify every documented command works against a disposable fixture.

## 3. Reconciliation and rollback evidence

- [ ] 3.1 Build a synthetic pre-ownership database fixture covering every ownership path and record sanitized baseline counts, stable-key hashes, lineage hashes, migration version, and commit; verify no credential or raw sensitive payload enters evidence.
- [ ] 3.2 Run the candidate migration and reconciliation twice on the populated copy and once on an empty database; verify the second populated run makes no changes and all spec scenarios have named evidence.
- [ ] 3.3 Exercise repository and direct-SQL ownerless, invalid-orphan, mismatched-parent, and second-live-Factory attempts while retaining valid detached tombstones and standalone watches; verify each invalid write is rejected and both Factory partitions remain unchanged.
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
