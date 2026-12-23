# ADR 0007: PostgreSQL persistence for Production Lines

- Status: Accepted
- Date: 2026-12-23

## Context

ADR 0004 defines Autofactum-owned Production Line drafts and immutable,
deterministically serialized published versions. Durable designer and runtime
slices require stable identities, concurrency-safe mutable drafts, and retained
publication history without changing the current Blueprint runtime.

## Decision

PostgreSQL stores a stable UUID Production Line identity, one mutable JSONB
draft, and immutable JSONB published versions. Drafts carry a positive,
monotonically increasing revision. Every update supplies the expected revision;
a stale or concurrent writer changes nothing and receives a conflict.

The `autofactum-workflow-schema` crate remains authoritative for parsing,
validation, canonical serialization, and SHA-256 calculation. Publication reads
the persisted draft, calls `LineDraft::publish`, and stores its canonical JSON
and exact 32-byte digest. PostgreSQL serializes publication per line and assigns
the next positive version number transactionally. A unique line/draft-revision
constraint makes repeated or concurrent publication of an unchanged revision
idempotent.

Published rows have no application mutation methods. A PostgreSQL trigger also
rejects direct UPDATE and DELETE statements, making history immutable beneath
the repository boundary.

The API and Factory Floor assets remain same-origin. Validation, not-found, and
revision-conflict responses are sanitized and do not expose database errors,
constraint names, or trigger messages.

## Operations and rollback

Migration 0017 is expand-only. Database backups made with the existing
`backup.sh` include identities, drafts, versions, digests, constraints, and the
immutability trigger. The existing restore procedure stops writers before
replacing database contents and therefore restores a consistent line history.

Application rollback retains migration 0017 and all Production Line rows. Older
images ignore the additive tables. Removing the tables or immutable history is
a separate destructive operation requiring a fresh backup and explicit review;
it is never part of automatic rollback.

## Boundaries

This decision does not execute Production Lines, resolve moving Git references,
bind current runs, rename Blueprint tables or APIs, or add designer UI. Future
runs may bind only to immutable published versions. Production Line execution
and migration of existing Blueprint runs remain later slices.
