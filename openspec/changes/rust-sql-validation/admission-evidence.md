## Pinned #83 admission trace

This is sanitized acceptance evidence for tasks 1.1 and 1.2; it does not authorize a live Run.

- Historical Run: `00000000-0000-0000-0000-000000000000` (terminal failed).
- Pinned workflow: `annymsMthd/autofactum-workflows`, `workflows/issue-to-pr.yaml`, commit `4b004a631bc4fa85c568739a16912ce2e3b3463d`.
- Pinned test source: `scripts/validate-change-set.py` from that workflow bundle. It accepts only nonempty `docs/*.md` additions or modifications and reports a `documentation-change` check.
- Sanitized authorized categories observed for the #83 candidate: documentation, Rust source, and SQL migration paths.

The mixed-scope fixture in `validation_scope.rs` preserves those categories without copying issue content. It proves that an unannotated legacy validator and an explicitly documentation-only validator both reject the grant before producer dispatch. The SQLx integration fixture uses the same categories with the declared `rust-sql-v1` capability while the pinned Build profile is unavailable; it verifies zero producer calls and a sanitized durable `node.failed` event. Prepared artifacts are classified again before staging so producer output cannot broaden a narrow grant.
