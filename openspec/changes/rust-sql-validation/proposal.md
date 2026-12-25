## Why
Factory Run 00000000-0000-0000-0000-000000000000 reached testing on #83 with a docs-only validator. Manual recovery severed the autonomous issue-to-PR path. This advances #10.

## What Changes
- Check approved path scope and installed validation capabilities before producer dispatch.
- Validate Rust and SQL changes in isolated Docker on the same candidate tree. Keep docs-only workflows narrow.
- Retain evidence for review and explicit recovery without granting publication authority.

## Capabilities
### New Capabilities
- `factory-validation`: trusted selection and candidate-bound Rust/SQL validation.

## Impact
Worker admission, operator Docker coordinator, test receipts and runbook. No live migration, new external access or approval changes.
