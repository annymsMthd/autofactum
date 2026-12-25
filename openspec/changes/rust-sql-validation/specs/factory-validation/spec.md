## ADDED Requirements
### Requirement: Preflight the authorized scope
The worker SHALL check that the pinned workflow and operator grant cover every permitted change category and that required validation tools are available before invoking a producer. Actual changes SHALL be checked again before execution. Producer output MUST NOT choose commands or broaden scope.

#### Scenario: Documentation-only mismatch
- **WHEN** authorized paths include Rust or SQL but only documentation validation is available
- **THEN** record a capability mismatch without generation, execution or publication

#### Scenario: Narrow scope remains narrow
- **WHEN** a documentation producer emits SQL
- **THEN** reject the artifact without escalating to a code profile

### Requirement: Isolated candidate validation
The operator SHALL test the exact staged tree with pinned offline tools, enforced resource limits and no host credentials, Docker socket or external egress. SQL changes SHALL use disposable PostgreSQL only. Mixed changes SHALL require every applicable check.

#### Scenario: Rust and migration succeed
- **WHEN** a mixed candidate passes locked Rust checks and fresh, upgrade and repeat migration checks
- **THEN** persist one same-Run receipt binding the tree, profile versions, command set and results before manual PR review

#### Scenario: Failed or interrupted validation
- **WHEN** any required check fails, times out or loses its receipt
- **THEN** block publication, retain sanitized diagnostics and verify cleanup or quarantine unresolved resources without automatic redispatch

#### Scenario: Changed tree on restart
- **WHEN** a stored pass belongs to a different tree or revoked grant
- **THEN** deny reuse and prevent publication
