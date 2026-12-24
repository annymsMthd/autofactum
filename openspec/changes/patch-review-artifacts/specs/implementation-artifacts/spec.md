## Purpose
Let the Factory make precise changes and provide review evidence for the exact result it tested.

## ADDED Requirements

### Requirement: Compatible mixed edits
The Factory SHALL accept bounded edits to existing UTF-8 files alongside authorized full additions and replacements in an isolated writable worktree only.

#### Scenario: Mixed batch
- **WHEN** a batch edits Rust, TypeScript and CSS and adds a text file
- **THEN** all changes appear together and untouched bytes remain identical

#### Scenario: Legacy input
- **WHEN** a permitted full-content replacement uses the previous contract
- **THEN** the result remains identical under the same policy

### Requirement: Validate before mutation
The Factory SHALL preflight the entire batch against the exact inspected revision, allowed repository and paths, edit ranges, size limits and secret policy before writing changes. Failures SHALL identify the reason without disclosing payloads or opening placeholder PRs.

#### Scenario: Drift
- **WHEN** the base commit differs even if the edits still fit
- **THEN** report base mismatch and write nothing

#### Scenario: Invalid edit
- **WHEN** an edit is malformed, overlaps another or targets unexpected bytes
- **THEN** reject the batch before mutation with the corresponding edit error

#### Scenario: Policy violation
- **WHEN** a target escapes through traversal or symlinks, violates an allowlist, exceeds limits or contains a detected secret
- **THEN** return a typed policy failure without applying any file

### Requirement: Atomic recovery
The Factory SHALL expose only complete results and reconcile interrupted attempts without duplicate effects.

#### Scenario: Mid-write failure
- **WHEN** writing a later file fails or the Worker stops before publication
- **THEN** discard partial state before retry and expose no partial result to downstream nodes

#### Scenario: Lost acknowledgement
- **WHEN** a Worker restarts after publication or uncertain PR submission
- **THEN** reuse verified results and reconcile provider state before any further submission

### Requirement: Review evidence
The Factory SHALL restrict screenshots to validated, bounded, secret-scanned PNG and WebP evidence under repository policy, linked to the Run and tested revision outside Git.

#### Scenario: Invalid evidence
- **WHEN** a binary is disguised, corrupt, unauthorized, oversized, unscannable or flagged for secrets
- **THEN** reject it with a typed failure and no review attachment or placeholder PR

#### Scenario: Factory UI delivery
- **WHEN** an Autofactum UI issue proceeds through investigation, planning, implementation and successful testing
- **THEN** the PR uses the tested changes without manual reconstruction and reviewers can retrieve matching screenshots absent from the commit

#### Scenario: Changed result
- **WHEN** the proposed tree no longer matches the tested tree
- **THEN** block publication until tests and evidence match the new result
