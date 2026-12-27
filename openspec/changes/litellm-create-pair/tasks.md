## 1. Producer
- [x] 1.1 Add versioned workflow and grant checks; test zero dispatch for stale pins, wrong paths, unavailable validators or missing provider.
- [x] 1.2 Implement bounded two-file creation and provenance. Test rejection of extra, missing, unsafe or existing paths and failure recovery. Regress v1 and A2A.
## 2. Verification
- [ ] 2.1 Verify disposable mixed Run, same-tree receipt, restart, manual gate, simulated publication and no merge.
- [ ] 2.2 Independently review both revisions, require CI and verify scoped worker connectivity and issue-only intake before live use. Preserve separate publication approval.
