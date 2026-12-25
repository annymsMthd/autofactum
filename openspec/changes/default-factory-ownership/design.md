# Design

## Context
See [proposal.md](proposal.md) for motivation and [factory-ownership/spec.md](specs/factory-ownership/spec.md) for behavior. The current schema has 35 application tables and no Factory key. Several configuration tables use installation-wide singleton keys, while most execution tables inherit identity through `workflow_runs` or another parent. `human_identities` describes a person, not permission to a Factory. SQLx migrations are forward-only, so application rollback after adding required ownership must restore the verified pre-migration database rather than pretend an old binary can keep writing the new schema.

## Goals / Non-Goals

**Goals:**
- Give every operational row an unambiguous, database-enforced Factory owner.
- Preserve all legacy IDs, history, references, configuration, and external-effect receipts.
- Make repository scope explicit and prepare efficient filtering for the next isolation milestone.
- Produce reproducible clean-install, populated-copy, rerun, failure, and restore evidence.

**Non-Goals:**
- Authenticate operators, define Factory membership policy, or grant access.
- Enable a second live Factory, row-level security, or claim cross-Factory isolation.
- Introduce Catalog, budget, artifact-store, or Production Line deployment models that do not yet exist.
- Migrate the live database as part of implementation or PR acceptance.

## Decisions

### 1. Add an installation-level Factory registry with one active default
Add `factories(id, slug, display_name, is_default, enabled, created_at, updated_at)`. A reserved unique `default` slug identifies the migration target. The migration inserts it once and reuses it on conflict, so reruns preserve the generated ID. Partial unique constraints permit exactly one default and at most one enabled Factory.

Tests may create disabled Factory rows to exercise inconsistent references, but API and workers resolve the enabled default at startup and refuse an absent, ambiguous, disabled, or non-default scope. This makes the current single-Factory boundary explicit without activating multi-Factory routing.

Alternative: hard-code one UUID in every installation. Rejected because exported records from separate installations would share an artificial identity. Alternative: accept a deployment variable during migration. Rejected because schema migration must be deterministic and unattended.

### 2. Keep identity installation-wide; make operational relationships Factory-scoped
The ownership inventory is:

| Class | Tables | Owning path |
| --- | --- | --- |
| Installation-wide | `factories`, `human_identities` | installation root; identity alone grants no Factory access |
| Factory roots | `blueprint_versions`, `workflow_runs`, `production_lines`, `automation_settings`, `github_app_connections`, `github_app_setup_states`, `github_merge_app_connections`, `github_merge_app_setup_states`, `github_merge_app_candidates`, `model_provider_connections`, `discord_connection_lifecycle`, `discord_reaction_watches`, `provider_identity_links`, `provider_identity_verifications`, `provider_interactions`, `human_approval_ineligible_identities` | direct `factory_id`; lifecycle is the durable connection registry and standalone watches remain valid without Run or gate parents |
| Line descendants | `production_line_drafts`, `production_line_versions` | `production_lines` |
| Discord descendants | `discord_connections`, `discord_connection_destinations` | durable `discord_connection_lifecycle`; credential metadata and allowlist may be removed while lifecycle/history survives |
| Run descendants | `run_events`, `approval_requests`, `node_executions`, `external_work_items`, `provider_operations`, `pull_request_approval_gates`, `human_approval_gates`, `provider_deliveries`, `approval_attestations`, `github_merge_executions`, `candidate_test_intakes`, `candidate_test_receipts`, `candidate_evidence_publications`, `candidate_evidence_read_grants` | `workflow_runs`, sometimes with an additional connection or node parent |

`_sqlx_migrations` is migration-engine metadata and is reported separately, not treated as application data. `discord_connection_lifecycle` is the durable Factory-scoped registry for a connection ID because its disconnected tombstone intentionally survives deletion of `discord_connections` credential metadata. The credential row references the lifecycle row, not the reverse. `discord_reaction_watches` is direct because a watch may be created before any Run or gate exists; its non-null connection ID references the durable lifecycle registry, while optional gate and delivery references must match its Factory when present. Historical provider interactions, links, verifications, and attestations that retain a connection ID use the same durable registry. Provider identity relationships remain Factory-scoped; the person record remains installation-wide.

Before adding those references, migration builds the registry from the union of lifecycle rows and every persisted connection-ID source. Historical tables accepted identifiers outside the lifecycle table's current regex, so the durable registry removes that restrictive database check and preserves the exact stored text under unique `(factory_id, connection_id)`; it never rewrites an identifier to fit the modern format. New connection configuration continues to enforce the existing strict application validator before persistence. Lifecycle adds a nullable, constrained quarantine reason used only for preserved non-operational legacy state. A missing lifecycle row with credential metadata is inserted as `ready` only when the ID passes the validator; a malformed credential-backed ID becomes `invalid` with `legacy_identifier_format`, and a history-only ID becomes `disconnected` with the same quarantine reason. Existing lifecycle state wins unless it claims operational status for a malformed ID, which preflight quarantines before constraints. The verifier reports source counts and rejects one connection ID mapped to conflicting Factory owners. Populated fixtures include both history-only and credential-backed `legacy:bot` identifiers.

The inventory is encoded in a version-controlled verifier rather than only this design table. The verifier compares its manifest with the live schema and fails if a future application table is unclassified.

Alternative: assign `human_identities` to one Factory. Rejected because the same person can later be a member of multiple Factories without the identity record itself conferring access.

### 3. Materialize Factory keys where they enforce joins, even for semantic descendants
All Factory-owned operational tables receive a non-null `factory_id` after backfill. Semantic descendants still derive ownership from their parent, but the materialized key enables indexed filtering and composite foreign keys. Parent tables expose unique `(factory_id, key...)` constraints. Child references include `factory_id`, so PostgreSQL rejects a child or bridge row whose Run, node, connection, line, approval, or evidence parent belongs to another Factory. Lifecycle rows and standalone reaction watches use their own direct key; credential metadata and historical connection references point to lifecycle, and optional Run/gate/delivery parents become composite only when populated.

`approval_attestations` and `production_line_versions` already reject all row updates through immutability triggers. The migration locks both tables, disables only the named user update trigger (retaining delete protection where separately defined), backfills `factory_id`, adds constraints, and re-enables the trigger within the same transaction. It asserts the expected trigger definitions before touching them and their enabled state afterward. A failure rolls the entire transaction back. Populated fixtures prove content/stable-key hashes are unchanged and that ordinary updates and deletes still fail after migration.

Existing global singleton and uniqueness constraints become Factory-scoped, for example `(factory_id, singleton)`, `(factory_id, provider)`, and Factory-scoped provider idempotency keys. Existing external IDs remain unchanged. The migration does not rewrite primary identifiers, JSON payloads, timestamps, event sequence numbers, attempts, or receipts.

Setup, rotation, disconnect, and startup cleanup acquire the same session-level PostgreSQL advisory lock derived from `(factory_id, connection_id)` on a dedicated connection. The lock is held across secret-file operations and database transaction commit, not merely transaction-scoped; process death releases it automatically. This serializes separate API processes and prevents cleanup from racing a reconnect.

With that lock held, connection configuration creates or locks the lifecycle parent, credential metadata, and destination allowlist in one transaction, ending in `ready` with no quarantine reason. Secret-file staging is reconciled around the transaction and cannot expose a ready row without the file. Disconnect commits a transaction that deletes credential metadata (preserving the destination cascade) and marks lifecycle `disconnected`, then removes the canonical secret idempotently before releasing the lock. A crash before commit leaves database state and canonical secret unchanged. A crash after commit may leave a file at rest, but the disconnected lifecycle and missing credential row make it unusable.

The API process, which alone has read-write access to the secret store, acquires the same lock per connection during startup cleanup before readiness. It deletes a canonical secret only when committed state has no credential row and a matching disconnected lifecycle row; a credential row in any allowed lifecycle state keeps the file. Missing lifecycle, conflicting metadata, or any other combination fails closed. The standard worker's read-only mount never owns cleanup and cannot bypass database readiness. Crash tests stop before commit and after commit before deletion, then verify retention or cleanup. Concurrency tests pause cleanup after commit, attempt reconnect from another API process, and prove reconnect waits until old-secret deletion finishes before installing the new secret. Watches and other history continue to reference lifecycle. Listing reads lifecycle before strict validation or credential access, so quarantined invalid/disconnected entries return sanitized visible state. Top-level readiness excludes only migration-quarantined non-operational entries; an ordinary active invalid/rotating integration still contributes failure.

Every human-approval selection stage—undelivered gate delivery, delivered-gate watch creation/attachment, and reaction polling—joins the candidate's Factory-matched lifecycle row and selects only non-quarantined `ready` connections before strict ID or credential access. Quarantined watches and gates remain unchanged and visible for audit but cannot become the oldest candidate. Tests inject failures before/after setup and disconnect filesystem/database steps, require recovery without a leaked ready secret or lost disconnected cleanup, require HTTP 200 for quarantine alone and HTTP 503 for a real active failure, reject malformed new setup, and prove a later healthy approval, watch, and merge stage advances despite older quarantined undelivered, delivered, and polling fixtures.

Alternative: put `factory_id` only on roots and rely on joins. Rejected because bridge tables with multiple parents could connect different owners, direct writes would not fail uniformly, and the next isolation milestone would require expensive ambiguous joins. Alternative: application-only checks. Rejected because workers and repair tools can bypass them.

### 4. Bind repositories to a typed Factory context
Introduce a typed `FactoryId` and require it when constructing storage repositories. Repository methods do not accept an arbitrary owner on each call; they use their bound scope and include it in every insert, update, lookup, lease, poll, and list query. API handlers, workers, schedulers, provider adapters, approval reconciliation, and merge reconciliation receive the same startup scope.

A missing or cross-Factory record returns the existing not-found/conflict boundary rather than revealing a foreign record. Database constraints remain authoritative. This change does not claim authorization because callers still run as one deployment identity.

### 5. Separate ordinary startup from explicit schema migration
API and standard-worker startup currently call `connect_and_migrate`, which could apply ownership changes to the configured database merely by starting a candidate binary. The API's canary and Docker review-rehearsal branches also migrate today. Replace every service-mode path with connection plus schema-version verification. If the ownership migration or any later migration is pending, the API (ordinary, canary, and Docker rehearsal) and workers exit before application queries and leave schema and `_sqlx_migrations` unchanged.

Only a dedicated migration command may run SQLx migrations. The command requires an explicit operator invocation and prints the target database identity and pending versions before applying them; canary and rehearsal harnesses invoke it as a separate prerequisite only for their disposable fixtures, never from service startup. This is an execution boundary, not a secret environment flag hidden in normal startup. Tests start each API mode and the standard worker against a pre-ownership database and prove refusal without mutation, then prove each mode starts against an explicitly pre-migrated fixture.

Alternative: retain automatic migration with an opt-in environment variable. Rejected because a stale deployment value or copied Compose configuration could silently authorize production mutation.

### 6. Use an expand/backfill/validate migration in one transaction
The ownership migration:
1. Creates the registry and default Factory.
2. Adds nullable Factory columns and new composite candidate keys.
3. Locks affected tables against concurrent writes for the short copy rehearsal.
4. Backfills roots and descendants to the default Factory.
5. Runs pre-constraint assertions for invalid orphans, duplicate defaults, mismatched parent paths, expected immutable-trigger definitions, and unchanged counts.
6. Performs the narrowly scoped immutable-table backfill described above, then adds composite foreign keys, Factory-scoped uniqueness, indexes, and `NOT NULL`.
7. Re-enables and verifies immutable triggers before commit and records only the normal SQLx migration version; reconciliation evidence is external and sanitized.

The implementation must test PostgreSQL's actual dependency order. It must not disable foreign keys or use deferred cleanup after application traffic resumes.

Alternative: multiple deploys with dual-write nullable columns. Deferred until scale requires it; the current database is small and issue acceptance requires a controlled copy rehearsal, while a partial nullable state would permit ambiguous writes.

### 7. Preserve direct-SQL evidence grant compatibility
The candidate evidence ACL is operator-provisioned with direct SQL rather than through `PgRunRepository`. Update the documented grant/revoke statement and HTTPS rehearsal to include the Factory resolved from the target Run. The download authorization function accepts the API repository's resolved `FactoryId` and filters the requested Run and every joined publication, grant, node, approval, Automation setting, and GitHub connection by that exact value; same-Factory joins alone are not sufficient. It never chooses an installation-wide singleton.

Compatibility tests provision and revoke a default-Factory grant exactly as operators do today, then prove download succeeds only with matching default-Factory settings and GitHub connection. A disabled fixture Factory with the same repository and token hash must not satisfy or confuse the default-Factory join. A second negative test requests the disabled Factory's own internally complete Run and authorization chain through the default-bound API and requires denial.

### 8. Verify with a manifest and cryptographic reconciliation
A copy-only verifier captures before and after:
- table and ownership classification;
- row counts;
- sorted primary-key or stable-key digests;
- foreign-key violation counts;
- Run/event/node/approval/merge/evidence lineage digests;
- default Factory identity and per-table owner counts;
- migration version and application commit.

It stores no secrets or raw sensitive payloads. Tests cover an empty database, a populated synthetic fixture that includes every ownership path, a second execution of the verifier and idempotent setup, ownerless and cross-Factory writes, and a deliberately inconsistent copy that must fail closed.

The Factory Run record links the issue, commit, test evidence, unsupported steps, independent review, and PR. Factory inability to create a migration or execute privileged database rehearsal is recorded as outside intervention rather than hidden.

### 9. Roll back by verified restore, not reverse mutation
Before any future live migration, create and verify a versioned backup while the Factory is idle. Acceptance rehearses restoring that backup into a fresh disposable PostgreSQL instance, checks the pre-migration schema and digests, and runs the prior application version's health and storage smoke tests. A failed migration transaction is rolled back by PostgreSQL; a completed migration is rolled back only by stopping new binaries and restoring the verified backup.

A destructive down migration is rejected because it could silently discard Factory ownership or new writes. Implementation and PR work remain copy-only; production migration requires separate authorization.

## Risks / Trade-offs
- **[Large constraint change can lock tables]** → Rehearse on a populated copy, measure lock duration and require an idle maintenance window before separately authorized live use.
- **[A missed table creates an ownership hole]** → Compare a checked-in manifest with `information_schema` and fail strict tests on unclassified tables.
- **[Redundant Factory keys can drift]** → Enforce composite foreign keys in PostgreSQL and test direct SQL bypasses.
- **[Backfill can weaken immutable history]** → Disable only named update triggers under a transaction lock, verify definitions/state, compare content hashes, and prove update/delete rejection after commit.
- **[Deleted Discord credentials can orphan history]** → Use lifecycle tombstones as the durable Factory-scoped connection registry and test retained watches plus foreign-Factory rejection.
- **[Legacy connection IDs may violate the modern setup format]** → Preserve exact text in a visibly quarantined registry row, exclude that state from readiness and polling, and retain strict validation plus ordinary failure semantics for new or active integrations.
- **[Factory-scoped uniqueness changes conflict semantics]** → Preserve behavior inside the default Factory and add explicit same-Factory conflict tests.
- **[Old binaries cannot insert required keys]** → Treat database restore and old-binary smoke as the only supported application rollback.
- **[Installation-wide identity could be mistaken for access]** → Keep authorization out of identity records and state explicitly that identity grants no Factory membership.
- **[Copy evidence can overstate production readiness]** → Label evidence copy-only and require separate live migration authorization.

## Migration Plan
1. Build a synthetic populated pre-ownership fixture covering every table and ownership path; capture the baseline manifest and digests.
2. Back up a disposable populated database and verify the backup can be listed and restored. Include interrupted legacy Discord setup with a valid ID, credential-backed and history-only `legacy:bot` IDs, a retained watch after disconnect, and an internally complete disabled-Factory evidence chain in fixtures.
3. Start ordinary, canary, and Docker-rehearsal API modes plus the standard worker against the pending pre-ownership schema; verify every mode refuses without changing schema or migration version and later starts against a separately pre-migrated fixture.
4. Invoke the dedicated migrator against the disposable copy, apply all migrations in one transaction, and run reconciliation.
5. Repeat on an empty database and rerun setup/reconciliation without data changes.
6. Attempt ownerless, invalid-orphan, and cross-Factory writes through repositories and direct SQL; require atomic rejection while preserving valid disconnected tombstones and watches retained after credential deletion. Verify immutable approval attestations and line versions reject updates/deletes, DB-first disconnect and API-owned startup cleanup survive pre/post-commit crashes, and quarantined undelivered/delivered gates and watches are skipped before credential access while later healthy approval, polling, and merge work advance.
7. Provision and revoke evidence grants through the documented direct-SQL path; verify explicit API-bound Factory filtering, overlapping values denial, and denial of the disabled Factory's own otherwise-complete chain.
8. Start the candidate API and workers bound to the default Factory and run existing storage, approval, provider, and recovery smoke tests.
9. Restore the pre-migration backup into a new database, compare the baseline, and run the prior application version's smoke tests.
10. Retain sanitized hashes, timings, Factory Run linkage, unsupported-step notes, and cleanup proof for independent review. Do not apply to the live database or enable another Factory.
