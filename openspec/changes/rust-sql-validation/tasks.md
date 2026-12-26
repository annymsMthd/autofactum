## 1. Admission
- [x] 1.1 Trace the pinned #83 workflow and reproduce the scope mismatch without a live Run.
- [x] 1.2 Implement trusted capability preflight and artifact scope recheck with negative tests.

## 2. Validation
- [ ] 2.1 Pin offline Rust formatting, Clippy and locked workspace tests with measured limits.
- [ ] 2.2 Exercise SQL against empty and populated disposable databases, verify reruns, failure rollback and cleanup.
- [ ] 2.3 Bind results to the authorized Run and tested tree; test denied reuse and interrupted jobs.

## 3. Delivery proof
- [ ] 3.1 Rehearse with simulated GitHub, verify no writes on failure, and document recovery.
- [ ] 3.2 Record a reviewed Factory Run through the matching PR under existing approval gates.
