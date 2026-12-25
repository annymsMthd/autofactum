# ADR 0008: Assign durable data to one default Factory

- Status: Proposed
- Date: 2026-12-25

## Context

Autofactum persists operational records without an explicit Factory owner. That is safe only while one installation-global execution scope exists. Before discovery or access isolation can be added, legacy records need one database-enforced owner without changing identifiers, immutable history, or external-effect receipts.

## Decision

Each installation creates and retains one generated default Factory identity. The registry permits disabled fixture rows for constraint tests, but partial unique indexes permit exactly one default and at most one enabled Factory. No API, worker input, route, or UI can create, select, or enable another Factory in this change.

Every operational table except `human_identities` materializes a non-null `factory_id`. The checked-in ownership manifest distinguishes Factory roots, Production Line descendants, Discord connection descendants, Run descendants, and the two installation-wide tables (`factories` and `human_identities`). Composite foreign keys require owned parents and descendants to remain in the same Factory even for direct SQL writes.

The durable Discord lifecycle registry owns connection-scoped configuration and history. Human identity remains installation-wide; identity links, verification, interactions, approvals, and provider evidence are Factory-scoped. Existing global singleton and uniqueness boundaries become Factory-scoped before disabled fixture data can coexist safely.

Storage repositories bind to the one enabled default `FactoryId` at startup. Callers do not supply an owner per operation. A missing, ambiguous, disabled, or non-default live scope fails closed, and foreign identifiers return the existing not-found or conflict boundary.

Schema mutation is an explicit operator action. API, worker, canary, and rehearsal service startup only verifies the expected migration set and refuses a pending ownership migration without changing `_sqlx_migrations` or application tables.

## Migration and evidence

Migration `0022` creates or reuses the generated default, backfills every classified owned table in one transaction, validates parent paths, then adds non-null, ownership, and same-Factory constraints. Immutable approval attestations and published Production Line versions retain their stable content and remain immutable.

A copy-only rehearsal records sanitized counts and stable-row fingerprints for every pre-existing application table before and after migration. It also proves clean install, SQLx rerun, invalid-write rejection, backup restoration, and prior-version usability. Raw sensitive payloads are never emitted as evidence.

## Rollback

A failed migration rolls back transactionally. A completed ownership migration is not reversed destructively. Rollback stops writers and restores the verified pre-migration backup into a fresh database, then verifies its schema and fingerprints before the prior application version resumes.

External effects cannot be rolled back by database restoration. Historical attestations, provider operations, merge reservations, and receipts remain part of reconciliation.

## Consequences

This establishes ownership, not cross-Factory authorization. A separate reviewed isolation milestone must add membership, authenticated selection, row-level or equivalent access enforcement, scheduling isolation, and multi-Factory identifier/idempotency rules before a second Factory can be enabled.
