# Proposal

## Why
Issue #79 needed manual reconstruction because whole-file text changes were unsafe for large files and could not carry screenshots. [#80](https://github.com/annymsMthd/autofactum/issues/80) should let the Factory deliver its own UI changes through review.

## What Changes
- Accept bounded exact-base edits alongside existing full text operations.
- Validate and apply a batch in isolation, with typed failures and restart recovery.
- Link scanned PNG/WebP evidence to the tested result without committing images.

## Capabilities
### New Capabilities
- `implementation-artifacts`: safe change application and review evidence from implementation through PR.
### Modified Capabilities
None.

## Impact
Worker change conversion, workflow output schemas, isolated test execution, durable artifact records and PR handoff. No change to merge authority or general-purpose object storage.
