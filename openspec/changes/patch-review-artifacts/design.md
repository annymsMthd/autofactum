# Design
## Context
The worker converts change.files into path/content FileChange entries for PullRequestPlan. See proposal.md. Preserve that downstream text interface where possible.
## Goals / Non-Goals
Produce one verifiable candidate for test and review. No generic binary commits, fuzzy patching, new merge authority or shared storage platform.
## Decisions
- Add a versioned structured edit with inspected SHA, path, original blob digest and ordered UTF-8 byte ranges with expected text and replacements. Reject ambiguous duplicate targets, invalid boundaries and overlaps. Prefer explicit ranges over fuzzy diff matching. Bind legacy inputs to trusted inspection records.
- Validate in memory under trusted per-item and total limits. Check normalized paths and parents without following links; scan inputs and reconstructed content. Create a fresh isolated checkout at that SHA, recheck and apply there. Publish a durable manifest only after all writes succeed, rather than reversing individual writes.
- Key receipts by Run, node, base and batch digest. Clean incomplete attempts on restart. Test the immutable candidate, verify its tree again before PR handoff and derive full contents from it. Reconcile existing branch and PR state on timeout rather than blindly resubmitting.
- Store images privately by digest with authorized Run access instead of committing or embedding them. Check actual format and decoded pixel limits, scan bytes, metadata and visible text, reject scan uncertainty. Bind evidence to candidate tree and test receipt.
## Risks / Trade-offs
- Decoder resource spikes → bound dimensions and bytes before full decode; isolate processing.
- Scanner misses → capture only sanitized fixtures, restrict retrieval and redact diagnostics. Scanning cannot guarantee absence of secrets.
- Crash debris → reap unreferenced staging areas after lease expiry, preserving committed receipts.
## Migration Plan
Deploy readers and additive receipt storage before enabling new producers. Canary on a reviewed UI issue. On rollback stop new submissions, drain or quarantine pending batches and preserve evidence; never reinterpret edits as legacy replacements.
