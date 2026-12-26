# Proposal

## Why

The worker currently resolves workflow bundles, issue intake, and pull-request output through one write-capable GitHub App identity. A Factory therefore cannot read workflows from a separately governed repository without extending write authority to that repository, which violates the least-privilege boundary required for the isolated #107 PR-only Run.

## What Changes

- Add a separately configured GitHub workflow-source identity that is limited to repository contents and metadata reads.
- Route workflow ref resolution and bundle file reads through the source identity while keeping target issue intake and pull-request publication on the existing target identity.
- Fail closed before issue intake or Run advancement when the configured workflow repository is not covered by the source identity or when source and target credential roles are not distinct.
- Persist and expose sanitized health/provenance for both credential roles without disclosing tokens, keys, or installation secrets.
- Preserve pinned workflow commit and content-digest behavior; this change does not add merge authority, bypass approvals, or authorize live intake.

## Capabilities

### New Capabilities
- `workflow-source-isolation`: Separately governed, read-only workflow repository access with fail-closed role separation and auditable pinned-source provenance.

### Modified Capabilities

None.

## Impact

- GitHub adapter setup and credential-provider types.
- Factory Floor GitHub connection setup, health, and sanitized status APIs/UI.
- Worker harness construction and workflow bundle loading.
- Storage migrations and repository methods for a distinct workflow-source connection.
- Deployment configuration and operator documentation for a second App secret.
- Tests covering permission manifests, repository scope, role separation, restart behavior, and denial before intake.
