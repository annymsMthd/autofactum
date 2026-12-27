## ADDED Requirements
### Requirement: Explicit create-pair admission
The worker SHALL require a reviewed create-pair workflow, matching Run grant, scoped LiteLLM configuration and mixed validator availability before generation. It SHALL accept only new crates/storage/tests/receipt_shape.rs and crates/storage/tests/fixtures/receipt_shape.sql at the approved repository and base for #107.
#### Scenario: Incompatible grant
- **WHEN** either path exists or any admission check fails
- **THEN** no provider call or fallback occurs
### Requirement: Bounded generation and delivery
The worker SHALL submit at most once, sending only approved issue text, repository/base identifiers, paths and trusted prompt/schema, without source blobs. It SHALL validate one scanned artifact creating exactly both files, bind both validators to its same-Run tree and require exact manual approval before publication. Merge SHALL remain unavailable.
#### Scenario: Successful pair
- **WHEN** both files pass the locked Rust and isolated SQL suites
- **THEN** the exact receipt and diff are available for manual review with no earlier GitHub writes
#### Scenario: Failure or interruption
- **WHEN** the response is invalid, validation fails or an attempt is interrupted
- **THEN** no automatic retry, A2A fallback or publication occurs
