# ADR 0002: PostgreSQL is the durable system of record

- Status: Accepted
- Date: 2026-12-22

PostgreSQL stores run state, event history, leases, approvals, and artifact metadata. State transitions and emitted events share a transaction. Workers remain stateless and replaceable.

Large artifacts will live in object storage and be referenced by immutable digest.
