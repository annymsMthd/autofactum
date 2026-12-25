## Why
In #80, the test node failed without proactive notice. Operators should not need to poll Factory Floor or keep a chat session open to spot a stopped Run.

## What Changes
- Let operators opt into terminal Run failure alerts for one or more configured destinations. Deliver through Discord first, behind a communication capability.
- Provide a safe Run reference for human review and optional external investigation. Preserve the original failure even when delivery fails.
- Exclude automatic repair, retries of the Run, approval, and enabling external bot access.

## Capabilities
### New Capabilities
- run-failure-notifications: Scoped routing, durable delivery and investigation correlation.

## Impact
#85 affects Factory Floor settings, API, storage, worker dispatch, communication adapters and operator docs. No existing approval destination becomes a subscriber by default.
