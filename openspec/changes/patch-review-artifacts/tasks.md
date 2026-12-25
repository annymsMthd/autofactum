# Tasks
## 1. Contract and validation
- [x] 1.1 Document and version structured edits; round-trip legacy and mixed Rust/TS/CSS plus addition fixtures.
- [x] 1.2 Implement exact-base and range checks; assert drift, overlap and malformed edits fail before any writes.
- [x] 1.3 Enforce repository, path, size and secret policy; verify traversal, symlinks, oversized batches and secret fixtures yield redacted typed failures and no PR.

Local proof: the workflow-schema artifact tests round-trip legacy and versioned
mixed changes, checking exact bytes. The worker
`contract_rejections_never_stage_or_reach_the_pr_provider` fixture checks
redacted typed rejections against a local Git repository, an empty staging store
and a simulated PR provider. No live integration is claimed.

## 2. Application and recovery
- [x] 2.1 Build isolated staging and durable receipts; inject failure after the first write and verify no partial result survives recovery.
- [x] 2.2 Feed verified candidate to tests and PR planning; reject changed trees and simulate lost acknowledgement without duplicate submission (local Harness and namespace script runner; simulated PR provider only; live integration remains disabled).
- [x] 2.3 Document recovery in DOGFOOD.md and exercise restart against an interrupted fixture.
## 3. Evidence
- [x] 3.1 Document limits and implement bounded PNG/WebP validation; test disguised, corrupt, oversized, unauthorized and secret-bearing images and scanner outage.
- [x] 3.2 Attach evidence to authorized Run and PR lineage; verify correct retrieval, foreign denial and absence from Git (private local store and simulated PR provider; live authorization and UI wiring remain open).
## 4. Integration
- [ ] 4.1 Run workspace tests and a reviewed Autofactum UI issue through investigation to PR; record Run, tested tree, screenshots and PR proving no manual reconstruction.
  - Workspace tests passed with disposable PostgreSQL 17; the reviewed live Run, tested tree, screenshots and PR are still outstanding.
  - Local prerequisites: pinned test routing, exact intake reservation, atomic successful receipt persistence/recovery, authenticated loopback runner admission and inherited job limits. A dedicated-service aggregate resource envelope is documented but not activated or verified in deployment.
  - Local prerequisites: operator-only exact-Run grants, trusted local Git inspection, durable producer binding, and pre-parse A2A response limits for submit and poll.
  - Local prerequisite: exact GitHub adapter handoff through the existing digest-bound manual gate, with loopback verification of stale approval, revoked grants and read-only restart recovery.
  - Local prerequisite: opt-in operator-only screenshot sidecar intake, scanned and bound to the tested candidate and existing manual PR approval; private publication after verified readback, with local restart tests.
  - Local prerequisite: authenticated screenshot discovery and exact-PR download, with an in-memory Factory Floor reviewer session and stale-view cleanup.
  - Disposable deployment checks: real loopback runner/Harness, PostgreSQL 17 evidence fixtures, local Nginx catalog/download and revocation checks, and effective 256 MiB/no-swap and 64-task limits passed. The local transient service lacked an effective CPU controller; the sandbox lacked pinned Cargo/Rust and its Node/npm could not run under the current address-space limit.
  - Disposable OCR check: the actual guard passed synthetic opaque and alpha PNG/WebP with Debian Bookworm Tesseract 5.3.0-2 and English data 1:4.1.0-2. Sanitized text was read and allowed, visible-only markers were rejected on both alpha backgrounds, and missing English data failed closed. Replay with `scripts/smoke-evidence-ocr.sh`.
  - Local prerequisite (#87): certificate-only pending review binds the exact diff, tree, passing profile/receipt, and PNG to a short-lived single-use inspection ID. No ordinary API decision or payload access for the marked workflow. The revised continuous HTTPS deployment rehearsal remains a separate verification step.
  - Still required: pass the pinned canary test with the deployed toolchain and full resource envelope (including CPU), verify OCR with the deployed worker configuration and verify production private mounts/HTTPS ingress, and record reviewed live proof. See the task 4.1 acceptance checklist in DOGFOOD.md. No automated screenshot capture or producer upload is provided by this intake.
