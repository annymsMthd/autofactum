## ADDED Requirements

### Requirement: Trusted profile admission
The scheduler and runner SHALL allow only Lightweight, Build or Browser under matching trusted policy and authorization for the exact task.
#### Scenario: Default
- **WHEN** a legacy task omits the profile
- **THEN** it receives Lightweight with existing restrictions including 256 MiB per-process address space
#### Scenario: Unauthorized escalation
- **WHEN** issue text, producer output or a mismatched request attempts to select another profile or override a limit
- **THEN** no expanded authority is granted and conflicting requests fail before launch
#### Scenario: Missing protection
- **WHEN** an explicit profile is unknown, unauthorized, unavailable or missing required effective controls
- **THEN** reject the job without fallback, execution or success receipt

### Requirement: Bounded isolated execution
Expanded profiles SHALL enforce finite process and aggregate resource budgets, zero swap, isolated writable scratch, no external network, no host secrets and immutable candidate source.
#### Scenario: Build
- **WHEN** an authorized Build job runs the pinned offline frontend suite
- **THEN** clean dependency installation, formatting, lint, typecheck, tests and build must succeed before issuing a passing receipt
#### Scenario: Browser
- **WHEN** an authorized Browser job tests the matching verified build
- **THEN** require a sandboxed browser to render and assert UI behavior, not merely fetch static assets
#### Scenario: Exhaustion
- **WHEN** a job exceeds its time or memory budget
- **THEN** terminate remaining job processes, clean scratch space and withhold a passing receipt

### Requirement: Profile-bound evidence
The scheduler SHALL bind test evidence to exact Run, candidate, command, toolchain and versioned profile digest and recheck authorization on reuse.
#### Scenario: Restart with changed policy
- **WHEN** a grant is revoked or any bound value changes before reuse
- **THEN** the old receipt cannot authorize publication or satisfy the new task
