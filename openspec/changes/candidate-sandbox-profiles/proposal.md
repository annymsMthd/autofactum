## Why
#90 unblocks #80. The current 256 MiB process virtual address limit prevents Node and browsers from reserving address space even without physical memory exhaustion. JITless runs do not prove the build works.

## What Changes
- Keep Lightweight as default. Add explicitly authorized Build and Browser profiles for distinct tasks.
- Verify actual enforcement and record profile identity with test evidence. Do not enable live intake.

## Capabilities
### New Capabilities
- candidate-sandbox-profiles: Trusted selection and bounded execution of candidate checks.

## Impact
Scheduler, operator grants, candidate runner, test receipts, deployment checks and #87. No new approval authority, network entitlement or production rollout.
