## Why
Issue #107 needs two new test files. LiteLLM v1 only edits one existing blob; the current workflow selects A2A. Do not spend the one authorized Run on an incompatible route.
## What Changes
Add opt-in create-only Rust/SQL test pair generation to the main worker. Require a new reviewed workflow pin, a matching private Run grant and a scoped LiteLLM connection. No global provider change.
## Capabilities
### New Capabilities
- litellm-create-pair: one bounded direct request creating two approved test files.
## Impact
Worker, provider, deployment configuration and separate workflows repository. Preserve v1, unrelated A2A routes, mixed receipts, manual publication and no merge. No migrations.
