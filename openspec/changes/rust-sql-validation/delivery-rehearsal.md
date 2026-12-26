# Task 3.1 simulated GitHub delivery rehearsal

This is a disposable acceptance path. It uses a loopback HTTP server as GitHub,
a temporary PostgreSQL 17 database, the pinned offline Rust/SQL validators and a
clean trusted checkout. It does not use GitHub credentials or mutate a real
repository.

The ignored worker regression
`artifact_scheduler_rust_sql_v1_to_simulated_pr` carries one mixed candidate
through the existing `rust-sql-v1` operator grant and durable same-Run receipt,
then through the exact manual pre-publication approval and simulated GitHub
adapter. The simulated remote accepts two blobs, the exact tested tree, commit,
reserved branch and PR, but deliberately loses the PR acknowledgement.

Before the first remote write, the regression removes the private source grant
and separately removes the repository from the GitHub App allowlist. Both cases
fail closed with zero simulated GitHub writes. After restoring authority, the
lost acknowledgement leaves the PR node running. A restarted worker observes a
branch without a visible PR and remains read-only; it does not create a second
branch or PR. Once the matching PR becomes observable, reconciliation records
the existing PR and completes the Run without another write.

## Recovery

1. Keep the Run, source grant, operator slot, candidate objects, test receipt,
   approval and publication intent unchanged.
2. Inspect the reserved branch and all PR states for that exact head. Do not
   move the ref, edit the intent, replace the receipt or repeat a write.
3. If the matching PR becomes readable, restart reconciliation for the same
   Run. It must only read and accept the exact repository, base, head, tree,
   action digest and PR metadata.
4. If no exact PR is readable, or any metadata differs, keep the node blocked
   for operator investigation. A new attempt requires a new approved Run and
   private slot; never reuse the old success receipt.
5. Quarantine an incomplete validation slot or unresolved isolated resources
   as described in `receipt-binding-evidence.md`; do not convert validation
   cleanup uncertainty into publication authority.

Run the proof only with local disposable prerequisites. Set `DATABASE_URL` to
a disposable PostgreSQL database, `AUTOFACTUM_TEST_WORKER_BINARY` to the locally
built worker, and `AUTOFACTUM_PREFLIGHT_TRUSTED` to a clean detached worktree at
the `trustedCommit` pinned by `crates/script-runner/src/rust-sql-handoff-v1.json`.
Then run:

```sh
cargo test --locked -p autofactum-worker --lib \
  rust_sql_v1_to_simulated_pr -- --ignored --nocapture
```
