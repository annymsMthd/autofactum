# Proposal

## Why
Autofactum currently stores lines, integrations, Runs, approvals, and evidence without a Factory owner, so adding discovery or a second Factory could expose installation-wide access by accident. Issue #83 establishes one explicit default Factory for all legacy data and rejects new records whose Factory ownership is absent or inconsistent before multi-Factory isolation work begins.

## What Changes
- Add a durable Factory identity and classify every persisted record as Factory-owned, indirectly Factory-owned through a parent, or intentionally installation-wide.
- Backfill one deterministic default Factory and attach all existing Factory-owned records without changing IDs, references, event order, execution history, or configured integrations.
- Enforce ownership consistency for new and updated records, including descendant records whose Factory must match their Run, line, connection, or other owning parent.
- Provide a copy-only migration rehearsal and evidence procedure that reconciles per-table counts and identifiers, proves a clean install and safe rerun, exercises rollback, and rejects ownerless or cross-Factory writes.
- Keep a second live Factory disabled; this change establishes ownership but does not claim cross-Factory access isolation.

## Capabilities

### New Capabilities
- `factory-ownership`: durable Factory identity, legacy default-Factory backfill, ownership invariants, and migration verification for persisted Autofactum data.

### Modified Capabilities
None.

## Impact
PostgreSQL migrations and constraints, storage repository interfaces and queries, API/worker call sites that create or mutate owned records, migration fixtures, and operator migration evidence. Existing record IDs and execution lineage remain stable. No live second Factory, authentication model, Catalog implementation, production activation, or cross-Factory authorization is introduced.
