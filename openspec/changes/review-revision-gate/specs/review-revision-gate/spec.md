## ADDED Requirements

### Requirement: Independent review with explicit outcomes
A configured Gate SHALL accept only authenticated independent reviewer decisions on its exact current subject and SHALL publish actionable blocking findings on the PR.
#### Scenario: Request changes
- **WHEN** an eligible reviewer requests changes on the current head
- **THEN** the PR shows the findings and correction criteria, and the Gate blocks merge and links the confirmed review to a revision
#### Scenario: Untrusted or stale input
- **WHEN** an ordinary comment, forged event, author self-review, superseded decision or stale head arrives
- **THEN** it cannot initiate revision or authorize merge
#### Scenario: Reject
- **WHEN** a verified reviewer explicitly rejects rather than requests changes
- **THEN** the Gate stops progression without scheduling revision

### Requirement: Durable bounded revision
The Factory SHALL validate a designated upstream Station and positive finite limit at publication and schedule at most one revision per blocking round in the same Run.
#### Scenario: Resume after interruption
- **WHEN** delivery acknowledgement is lost or a consumed event repeats after restart
- **THEN** reconcile the existing review and attempt without duplicate comments, attempts or charges
#### Scenario: Feedback delivery
- **WHEN** revision is admitted
- **THEN** a fresh Station attempt receives original typed inputs, the candidate reference and scoped findings as data, retaining previous attempts for audit
#### Scenario: Exhaustion
- **WHEN** another revision would exceed the configured attempt or cost limit
- **THEN** block merge and escalate with the unresolved findings instead of retrying

### Requirement: Revalidate revised work
The Factory SHALL require a tested revised candidate and fresh independent review before allowing progression.
#### Scenario: Updated candidate
- **WHEN** the Station returns a correction
- **THEN** rerun affected checks, update the same PR only against its expected head, invalidate prior dependent approvals and require review of the new head
#### Scenario: Approval
- **WHEN** the exact current revision passes independent review with no outstanding blockers
- **THEN** only this Gate is satisfied and all separate checks, human approvals and merge policies remain mandatory

### Requirement: Separate revision authority and serialize irreversible actions
The Factory SHALL require a separately authorized revision executor scoped to repository, PR, branch and reviewed head. It SHALL mutually exclude merge submission and revision across Runs and restarts, invalidating unsubmitted merge reservations before revision dispatch.

#### Scenario: Concurrent contributor update
- **WHEN** a contributor advances the branch after validation but before the revision write
- **THEN** the provider MUST atomically reject the stale expected head, preserve the contributor commit and require fresh review without retry or force push

#### Scenario: Missing authority or provider guarantee
- **WHEN** only github.merge permission exists or atomic expected-head fast-forward enforcement is unavailable
- **THEN** the Factory MUST refuse the update; even authorized writes may only append a direct child to the reviewed head on the same PR subject to branch protection

#### Scenario: Merge submission races blocking review
- **WHEN** a merge is submitting or uncertain, including after restart
- **THEN** record feedback but block revision dispatch and branch mutation without resubmitting the merge; an open PR alone is insufficient to unblock
- **AND** confirmed exact-head merge completes once without revision; unresolved or conflicting state requires operator investigation; only definitive exclusion of a late merge permits a new governed attempt after fresh head and authority checks
