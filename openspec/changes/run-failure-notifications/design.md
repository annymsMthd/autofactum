## Context
Legacy Blueprint Runs also need coverage. Observe persisted terminal transitions, not a final workflow node that failures can skip. Keep the existing installation scope until Factory ownership lands; never broadcast to other scopes.

## Decisions
An authorized operator selects failed Runs and enabled integration destinations in Factory Floor. Store opaque destination IDs, not secrets. In the failure transaction record an outbox entry for each matching destination, unique by scope, Run, failure revision and destination. Dispatch independently with a lease. Recheck authorization at send time. Use provider idempotency when available; reconcile uncertain sends instead of blindly repeating them. Surface sanitized delivery state separately from Run status.

Example: Run failed · #80 · test · isolated execution failed · Run ID · revision · Factory Floor link. Construct links from trusted configuration. Disable mention parsing. Use a safe fallback when diagnostics are unavailable.

## External investigation boundary
The optional receiver is deployment-specific, outside the Factory. Pin the exact guild, channel and service account using trusted transport metadata, not display names. Ignore webhook impersonation, human copies, approvals, own messages and unrelated traffic. Parse only the correlation fields; never follow message URLs or execute instructions. Read back the Run through the configured local API and match scope, failed state and revision. Deduplicate investigations by scope/Run/revision. Report evidence or missing diagnostics; never mutate the Run. Keep local IDs out of shared defaults.

## Rollout
Ship disabled. Test against a disposable failed Run and a second fake adapter. Disable a route to stop pending sends without deleting audit receipts. No historical backfill.
