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
| Factory roots | `blueprint_versions`, `workflow_runs`, `production_lines`, `automation_settings`, `github_app_connections`, `github_app_setup_states`, `github_merge_app_connections`, `github_merge_app_setup_states`, `github_merge_app_candidates`, `model_provider_connections`, `discord_connections`, `provider_identity_links`, `provider_identity_verifications`, `provider_interactions`, `human_approval_ineligible_identities` | direct `factory_id` |
| Line descendants | `production_line_drafts`, `production_line_versions` | `production_lines` |
| Discord descendants | `discord_connection_destinations`, `discord_connection_lifecycle` | `discord_connections` |
| Run descendants | `run_events`, `approval_requests`, `node_executions`, `external_work_items`, `provider_operations`, `pull_request_approval_gates`, `human_approval_gates`, `provider_deliveries`, `approval_attestations`, `github_merge_executions`, `discord_reaction_watches`, `candidate_test_intakes`, `candidate_test_receipts`, `candidate_evidence_publications`, `candidate_evidence_read_grants` | `workflow_runs`, sometimes with an additional connection or node parent |

`_sqlx_migrations` is migration-engine metadata and is reported separately, not treated as application data. Provider identity relationships remain Factory-scoped because their verification and interaction provenance depends on a Factory-owned connection; the person record remains installation-wide.

The inventory is encoded in a version-controlled verifier rather than only this design table. The verifier compares its manifest with the live schema and fails if a future application table is unclassified.

Alternative: assign `human_identities` to one Factory. Rejected because the same person can later be a member of multiple Factories without the identity record itself conferring access.

### 3. Materialize Factory keys where they enforce joins, even for semantic descendants
All Factory-owned operational tables receive a non-null `factory_id` after backfill. Semantic descendants still derive ownership from their parent, but the materialized key enables indexed filtering and composite foreign keys. Parent tables expose unique `(factory_id, key...)` constraints. Child references include `factory_id`, so PostgreSQL rejects a child or bridge row whose Run, node, connection, line, approval, or evidence parent belongs to another Factory.

Existing global singleton and uniqueness constraints become Factory-scoped, for example `(factory_id, singleton)`, `(factory_id, provider)`, and Factory-scoped provider idempotency keys. Existing external IDs remain unchanged. The migration does not rewrite primary identifiers, JSON payloads, timestamps, event sequence numbers, attempts, or receipts.

Alternative: put `factory_id` only on roots and rely on joins. Rejected because bridge tables with multiple parents could connect different owners, direct writes would not fail uniformly, and the next isolation milestone would require expensive ambiguous joins. Alternative: application-only checks. Rejected because workers and repair tools can bypass them.

### 4. Bind repositories to a typed Factory context
Introduce a typed `FactoryId` and require it when constructing storage repositories. Repository methods do not accept an arbitrary owner on each call; they use their bound scope and include it in every insert, update, lookup, lease, poll, and list query. API handlers, workers, schedulers, provider adapters, approval reconciliation, and merge reconciliation receive the same startup scope.

A missing or cross-Factory record returns the existing not-found/conflict boundary rather than revealing a foreign record. Database constraints remain authoritative. This change does not claim authorization because callers still run as one deployment identity.

### 5. Use an expand/backfill/validate migration in one transaction
The ownership migration:
1. Creates the registry and default Factory.
2. Adds nullable Factory columns and new composite candidate keys.
3. Locks affected tables against concurrent writes for the short copy rehearsal.
4. Backfills roots and descendants to the default Factory.
5. Runs pre-constraint assertions for orphans, duplicate defaults, mismatched parent paths, and unchanged counts.
6. Adds composite foreign keys, Factory-scoped uniqueness, indexes, and `NOT NULL`.
7. Records only the normal SQLx migration version; reconciliation evidence is external and sanitized.

The implementation must test PostgreSQL's actual dependency order. It must not disable foreign keys or use deferred cleanup after application traffic resumes.

Alternative: multiple deploys with dual-write nullable columns. Deferred until scale requires it; the current database is small and issue acceptance requires a controlled copy rehearsal, while a partial nullable state would permit ambiguous writes.

### 6. Verify with a manifest and cryptographic reconciliation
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

### 7. Roll back by verified restore, not reverse mutation
Before any future live migration, create and verify a versioned backup while the Factory is idle. Acceptance rehearses restoring that backup into a fresh disposable PostgreSQL instance, checks the pre-migration schema and digests, and runs the prior application version's health and storage smoke tests. A failed migration transaction is rolled back by PostgreSQL; a completed migration is rolled back only by stopping new binaries and restoring the verified backup.

A destructive down migration is rejected because it could silently discard Factory ownership or new writes. Implementation and PR work remain copy-only; production migration requires separate authorization.

## Risks / Trade-offs
- **[Large constraint change can lock tables]** → Rehearse on a populated copy, measure lock duration and require an idle maintenance window before separately authorized live use.
- **[A missed table creates an ownership hole]** → Compare a checked-in manifest with `information_schema` and fail strict tests on unclassified tables.
- **[Redundant Factory keys can drift]** → Enforce composite foreign keys in PostgreSQL and test direct SQL bypasses.
- **[Factory-scoped uniqueness changes conflict semantics]** → Preserve behavior inside the default Factory and add explicit same-Factory conflict tests.
- **[Old binaries cannot insert required keys]** → Treat database restore and old-binary smoke as the only supported application rollback.
- **[Installation-wide identity could be mistaken for access]** → Keep authorization out of identity records and state explicitly that identity grants no Factory membership.
- **[Copy evidence can overstate production readiness]** → Label evidence copy-only and require separate live migration authorization.

## Migration Plan
1. Build a synthetic populated pre-ownership fixture covering every table and ownership path; capture the baseline manifest and digests.
2. Back up a disposable populated database and verify the backup can be listed and restored.
3. Apply all migrations from the prior released schema to the candidate schema in one transaction and run reconciliation.
4. Repeat on an empty database and rerun setup/reconciliation without data changes.
5. Attempt ownerless, orphaned, and cross-Factory writes through repositories and direct SQL; require atomic rejection.
6. Start the candidate API and workers bound to the default Factory and run existing storage, approval, provider, and recovery smoke tests.
7. Restore the pre-migration backup into a new database, compare the baseline, and run the prior application version's smoke tests.
8. Retain sanitized hashes, timings, Factory Run linkage, unsupported-step notes, and cleanup proof for independent review. Do not apply to the live database or enable another Factory.
