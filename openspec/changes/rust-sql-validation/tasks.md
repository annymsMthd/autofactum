## 1. Admission
- [x] 1.1 Trace the pinned #83 workflow and reproduce the scope mismatch without a live Run.
- [x] 1.2 Implement trusted capability preflight and artifact scope recheck with negative tests.

## 2. Validation
- [x] 2.1 Pin offline Rust formatting, Clippy and locked workspace tests with measured limits.
- [x] 2.2 Exercise SQL against empty and populated disposable databases, verify reruns, failure rollback and cleanup.
  - Exact-head operator proof uses independently trusted storage fixtures against a pinned disposable PostgreSQL 17 sidecar. It requires fresh, populated upgrade, same-database repeat and rollback execution evidence, resource telemetry and verified database/container/volume cleanup.
- [ ] 2.3 Bind results to the authorized Run and tested tree; test denied reuse and interrupted jobs.
  - Existing evidence covers legacy LightweightV1 only; mixed RustSqlV1 operator execution and reuse proof are required.

## 3. Delivery proof
- [ ] 3.1 Rehearse with simulated GitHub, verify no writes on failure, and document recovery.
- [ ] 3.2 Record a reviewed Factory Run through the matching PR under existing approval gates.
