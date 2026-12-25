# Spec Delta

## Purpose

Defines how Autofactum assigns persisted operational data to a Factory while preserving legacy history and preventing ambiguous or inconsistent ownership.

## ADDED Requirements

### Requirement: Every persisted record has a defined ownership class
The system SHALL classify every application table as directly Factory-owned, indirectly Factory-owned through an enforced parent, or intentionally installation-wide, and SHALL expose the classification used by migration verification.

#### Scenario: Complete ownership inventory
- **WHEN** an operator runs ownership verification against the current schema
- **THEN** every non-migration application table is reported exactly once with its ownership class and owning path

#### Scenario: Indirect ownership is traceable
- **WHEN** a Run descendant is inspected
- **THEN** its Factory is deterministically resolved through enforced references to the owning Run or resource

#### Scenario: Detached operational history remains valid
- **WHEN** a connection credential is deleted while its lifecycle tombstone or standalone provider watch remains without a Run or gate parent
- **THEN** the history retains direct Factory ownership through the durable connection registry and remains valid without inventing a live credential parent

#### Scenario: Interrupted legacy connection setup is reconciled
- **WHEN** legacy credential, allowlist, watch, or interaction rows exist without a lifecycle row, including an identifier outside the current new-connection format
- **THEN** migration creates the missing durable registry parent in the same default Factory without rewriting the identifier or losing configuration or history, quarantines malformed credential-backed IDs rather than making them operational, and keeps invalid or disconnected entries listable without credential access

#### Scenario: Quarantined legacy history does not fail service readiness
- **WHEN** the default Factory is otherwise healthy and contains only malformed legacy connections quarantined by migration
- **THEN** API readiness remains healthy while the connections are visibly invalid, and a non-quarantined active integration failure still makes readiness fail

#### Scenario: Quarantined Discord work cannot stall workers
- **WHEN** a quarantined legacy connection has an active historical watch or an eligible approval awaiting delivery or watch attachment
- **THEN** all remain visible for audit but are ineligible at every delivery, attachment, and polling selection boundary, and later healthy approvals, watches, and merge processing continue to advance

### Requirement: Legacy data belongs to one deterministic default Factory
The migration SHALL create or reuse one stable default Factory and assign every legacy Factory-owned record to it without changing existing record identifiers, references, ordering, or execution history.

#### Scenario: Populated database backfill
- **WHEN** the migration runs on a populated pre-ownership database copy
- **THEN** all legacy Factory-owned roots and descendants resolve to the default Factory and pre-migration counts, identifiers, references, Run events, node attempts, approvals, and external-effect receipts reconcile

#### Scenario: Migration rerun
- **WHEN** ownership migration or its reconciliation procedure is rerun after success
- **THEN** it selects the same default Factory, creates no duplicate ownership records, and reports no new data changes

#### Scenario: Immutable history remains protected
- **WHEN** legacy approval attestations and published Production Line versions receive their Factory owner during migration
- **THEN** their existing content and identifiers remain unchanged and ordinary updates or deletes are still rejected after migration

### Requirement: Clean installations enforce ownership from the first write
A newly initialized database SHALL contain the default Factory and SHALL require valid Factory ownership for all Factory-owned roots while preserving enforced ownership through descendants.

#### Scenario: Clean installation
- **WHEN** all migrations are applied to an empty database
- **THEN** exactly one enabled default Factory exists and owned records can be created only within that Factory

#### Scenario: Ownerless root write
- **WHEN** a client attempts to create a Factory-owned root without a valid Factory
- **THEN** the write is rejected atomically and no descendant or audit record is persisted

### Requirement: Ownership consistency is enforced at persistence boundaries
The system SHALL reject a write when any referenced Factory-owned records do not resolve to the same Factory, including writes made by API handlers, workers, schedulers, background reconciliation, or direct repository methods.

#### Scenario: Cross-Factory reference
- **WHEN** a write combines a Run, line, integration, approval, evidence record, or other owned resource from different Factories
- **THEN** the write is rejected atomically without changing either Factory's records

#### Scenario: Inconsistent descendant write
- **WHEN** a descendant names or derives ownership that conflicts with its enforced parent
- **THEN** the database rejects the write even if the caller bypasses an application-level check

#### Scenario: Consistent default-Factory operation
- **WHEN** existing single-Factory API and worker paths create and advance records after migration
- **THEN** they preserve the default Factory owner and existing externally observable behavior

#### Scenario: Disconnect crash is reconciled
- **WHEN** a process stops before or after the disconnect database commit
- **THEN** an uncommitted connection retains its canonical secret, while a committed disconnected connection cannot use the secret and API startup deletes any leftover before readiness; ambiguous state fails closed

#### Scenario: Reconnect cannot race secret cleanup
- **WHEN** setup or rotation races disconnect cleanup or startup reconciliation for the same Factory connection
- **THEN** one cross-process connection lock serializes the entire database and filesystem mutation so cleanup cannot delete a newly committed secret

#### Scenario: Bound service refuses a foreign complete chain
- **WHEN** a disabled Factory has a complete internally consistent Run, evidence grant, settings, and integration chain
- **THEN** an API bound to the enabled default Factory refuses access to that chain even when repository and token values overlap

### Requirement: Ownership migration is recoverable and evidenced
The migration procedure SHALL run on a database copy, record before-and-after reconciliation evidence, fail closed on inconsistencies, and provide a verified restoration path before live migration is considered.

#### Scenario: Preflight inconsistency
- **WHEN** the database copy contains an ownerless, invalid orphan, duplicate-default, or ownership-inconsistent record
- **THEN** migration or verification stops with a sanitized diagnostic and does not report readiness

#### Scenario: Service startup cannot apply ownership migration
- **WHEN** any API mode, standard worker, canary, or Docker rehearsal starts against a database where the ownership migration is pending
- **THEN** startup refuses without changing the schema or migration version and directs the operator to the separately authorized migration path

#### Scenario: Rollback rehearsal
- **WHEN** the migrated copy is discarded and restored from the verified pre-migration backup
- **THEN** the restored database matches the pre-migration schema and reconciliation baseline and remains usable by the prior application version

#### Scenario: Unsupported migration step
- **WHEN** any rehearsal step requires external intervention or cannot be performed by the Factory Run
- **THEN** the evidence records the unsupported step, responsible actor, exact boundary, and resulting verification without claiming end-to-end automation

### Requirement: Ownership does not activate multi-Factory operation
The change SHALL NOT enable a second live Factory or claim cross-Factory authorization; additional Factories remain unavailable until the isolation milestone is approved and verified.

#### Scenario: Attempt to enable another live Factory
- **WHEN** an operator attempts to enable or route work to a second Factory under this change
- **THEN** the operation is refused and the default Factory continues operating unchanged
