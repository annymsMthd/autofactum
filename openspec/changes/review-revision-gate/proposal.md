## Why
#88: a reviewer needs to return actionable feedback to an automated Station without failing the entire Run or asking a human to relay comments.

## What Changes
Add an opt-in Review Gate with three outcomes: approve, request changes, reject. A verified request for changes starts bounded rework. No change to existing human-only gates.

## Capabilities
### New Capabilities
- review-revision-gate: independent PR review, actionable findings and durable Station revisions.

## Impact
Production Line validation, scheduler, review adapter, persistence, Factory Floor and audit trail. No new deployment authority or automatic relaxation of repository rules.
