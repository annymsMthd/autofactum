## Pinned #83 admission trace

This is sanitized acceptance evidence for tasks 1.1 and 1.2; it does not authorize a live Run.

- Historical Run: `00000000-0000-0000-0000-000000000000` (terminal failed).
- Pinned workflow: `annymsMthd/autofactum-workflows`, `workflows/issue-to-pr.yaml`, commit `4b004a631bc4fa85c568739a16912ce2e3b3463d`.
- Pinned test source: `scripts/validate-change-set.py` from that workflow bundle. It accepts only nonempty `docs/*.md` additions or modifications and reports a `documentation-change` check.
- Sanitized authorized categories observed for the #83 candidate: documentation, Rust source, and SQL migration paths.

The mixed-scope fixture in `validation_scope.rs` preserves those categories without copying issue content. It proves that an unannotated legacy validator and an explicitly documentation-only validator both reject the grant before producer dispatch. The SQLx integration fixture uses the same categories with the declared `rust-sql-v1` capability while the pinned Build profile is unavailable; it verifies zero producer calls and a sanitized durable `node.failed` event. Prepared artifacts are classified again before staging so producer output cannot broaden a narrow grant.

The scheduler regression replays the original workflow YAML and its referenced
files byte-for-byte from the saved workflow Git pin. The mixed grant fails on
`implement` at attempt zero, after investigation and planning, with no producer
or test dispatch. A docs-only grant without a validation field uses the pinned
docs capability and can pass the candidate-bound historical validator.

The historical PR needs both `implement` and `test` and has no manual
pre-publication approval; its Discord gate is downstream of PR creation. A
passing docs candidate therefore ends with a recorded PR-node failure, before
any publication attempt. Recover through a new, reviewed workflow pin and a
fresh Run and grant: use the exact publisher's single test dependency and
manual pre-publication approval, and a validator covering the approved paths.
Do not mutate the historical pin, reuse its test receipt, or fall back to the
historical PR or merge route.
