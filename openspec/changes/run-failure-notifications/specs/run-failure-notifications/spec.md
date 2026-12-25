## ADDED Requirements

### Requirement: Configurable failure routing
The Factory SHALL allow authorized operators to enable and disable terminal Run failure subscriptions for configured, in-scope communication destinations, supporting Discord first.
#### Scenario: Scoped fan-out
- **WHEN** a Run enters failed state with two distinct subscribed destinations
- **THEN** each receives its own delivery record and no other destination does
#### Scenario: No incidental alerts
- **WHEN** a Run succeeds, waits for approval, retries internally without terminal failure, or fails with no subscription
- **THEN** no failure alert is emitted
#### Scenario: Revoked destination
- **WHEN** a destination loses authorization before dispatch
- **THEN** dispatch is blocked and recorded without falling back to another channel

### Requirement: Safe actionable alert
The adapter SHALL send the Run ID, failure revision, failed node if known, safe reason, trusted Run link and source issue when available without raw logs, secrets, mentions or approval controls.
#### Scenario: Untrusted diagnostic
- **WHEN** a test failure includes a token, a mention and an arbitrary URL
- **THEN** only a safe classification or generic fallback and trusted identifying fields are delivered
#### Scenario: Investigation handoff
- **WHEN** a receiver looks up the emitted Run ID and failure revision
- **THEN** it can correlate the failure without using message text as authority and the notification grants no execution or approval rights

### Requirement: Durable delivery independent of execution
The Factory SHALL persist delivery intent atomically with failure, deduplicate per failure and destination, and expose delivery outcomes independently.
#### Scenario: Restart and replay
- **WHEN** the worker restarts after persistence or reprocesses the same failure after confirmed delivery
- **THEN** pending delivery resumes and confirmed delivery is not repeated
#### Scenario: Provider outage
- **WHEN** one provider definitively rejects delivery transiently
- **THEN** bounded backoff applies only to that destination, exhaustion is visible and the original Run stays failed
#### Scenario: Unknown outcome
- **WHEN** a non-idempotent provider may have accepted a send before a crash
- **THEN** the delivery is marked uncertain for reconciliation rather than blindly resent
