# Spec Delta

## Purpose

Defines least-privilege workflow repository access that remains separate from target issue intake, pull-request publication, and merge authority.

## ADDED Requirements

### Requirement: Dedicated read-only workflow-source identity
The Factory SHALL access configured workflow repositories through a credential role whose requested and granted GitHub permissions are limited to repository contents and metadata reads.

#### Scenario: Read-only source installation is accepted
- **WHEN** an administrator completes workflow-source setup for an installation limited to the configured workflow repository with contents-read and metadata-read permissions
- **THEN** the Factory records the installation as ready for workflow-source reads

#### Scenario: Write-capable source installation is rejected
- **WHEN** the workflow-source token or installation grants issue, pull-request, administration, or contents-write permission
- **THEN** the Factory marks workflow-source setup not ready and performs no issue intake or Run advancement

### Requirement: Credential roles remain distinct
The Factory MUST store and resolve workflow-source credentials independently from target publication and merge credentials, and MUST NOT fall back from the source role to either write-capable role.

#### Scenario: Source credential is missing
- **WHEN** automation settings reference a workflow repository and no ready source credential covers it
- **THEN** the worker reports a source-credential readiness error before querying target issues

#### Scenario: Source and target resolve to the same identity
- **WHEN** the configured source and target roles resolve to the same App identity or secret material
- **THEN** the Factory rejects the configuration before issue intake or Run advancement

#### Scenario: Source token issuance fails
- **WHEN** the source provider cannot issue a repository-scoped read token
- **THEN** the Factory returns a source-read failure without attempting the target publication credential

### Requirement: Repository scope is enforced before reads
The Factory SHALL resolve source credentials only for repositories explicitly assigned to the workflow-source installation and SHALL deny every other repository.

#### Scenario: Configured workflow repository is covered
- **WHEN** the workflow repository is present in the source installation repository set
- **THEN** the Factory may resolve its configured ref and read the workflow bundle files

#### Scenario: Configured workflow repository is not covered
- **WHEN** the workflow repository is absent from the source installation repository set
- **THEN** the Factory fails closed before reading workflow content or querying target issues

### Requirement: Workflow reads and target writes use their assigned roles
The Factory SHALL use the source role only for workflow commit resolution and bundle reads, while target issue intake and pull-request publication SHALL continue to use the target role.

#### Scenario: Workflow bundle is loaded
- **WHEN** the worker resolves the configured workflow ref and reads the workflow file and referenced files
- **THEN** every GitHub request for those operations uses the source credential role

#### Scenario: Target issue is imported
- **WHEN** the worker queries or comments on an eligible target issue
- **THEN** the request uses the target credential role and not the source role

#### Scenario: Pull request is published
- **WHEN** an approved publication node writes a branch or pull request
- **THEN** the request uses the target credential role and not the source role

### Requirement: Pinned source provenance is preserved
The Factory SHALL bind each admitted blueprint to the source repository, exact resolved commit, workflow path, referenced file content, and existing content digest without introducing mutable-ref reads during Run execution.

#### Scenario: Bundle is admitted
- **WHEN** the source role successfully loads a workflow bundle
- **THEN** the resulting blueprint records the exact source commit and content digest before any target issue becomes a Run

#### Scenario: Source ref moves after admission
- **WHEN** the configured source ref changes after a blueprint version is created
- **THEN** an existing Run continues using its pinned blueprint and does not reload content from the moved ref

### Requirement: Role health is visible without secrets
The Factory SHALL expose separate sanitized readiness and repository coverage for workflow-source, target-publication, and merge roles without returning tokens, private keys, installation secrets, or secret paths.

#### Scenario: Operator checks GitHub health
- **WHEN** an authorized operator requests GitHub connection health
- **THEN** the response identifies each role's readiness and covered repositories without sensitive credential material

#### Scenario: Worker restarts
- **WHEN** a worker restarts with persisted source and target connections
- **THEN** it revalidates role separation and repository coverage before resuming polling
