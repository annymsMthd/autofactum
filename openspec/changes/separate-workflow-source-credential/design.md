# Design

## Context

See `proposal.md` for motivation and `specs/workflow-source-isolation/spec.md` for the behavioral contract.

The worker currently constructs one `StoredGithubCredentialProvider` and passes it to `GithubRepositoryReader`, `CredentialedGithubIssueIntake`, `GovernedGithubOutput`, and exact artifact publication. `load_bundle` resolves the configured workflow ref and reads every referenced file before issue intake, but the credential provider loads one singleton ordinary GitHub App connection from storage. The merge lane already has a separate provider, connection table, and secret path.

For the isolated #107 Run, the target App may write only to `annymsMthd/autofactum`; the workflow repository must be readable without granting that App write authority to `annymsMthd/autofactum-workflows`. Setup remains interactive, secrets remain in the private state directory, and no live intake is authorized by this design.

## Goals / Non-Goals

**Goals:**
- Make workflow-source access a separately configured and auditable read-only role.
- Enforce role separation before any target issue query, comment, Run creation, or Run advancement.
- Preserve exact-commit bundle pinning and current target publication and merge gates.
- Keep setup, health, caching, rotation, and restart behavior consistent with existing App connections while retaining separate state.

**Non-Goals:**
- Supporting a local filesystem or mutable checkout as a production workflow source.
- Adding merge authority or changing human approval semantics.
- Automatically installing Apps, widening repository selections, labeling issues, or starting a Factory Run.
- Generalizing all provider credentials in this change.

## Decisions

### 1. Add a dedicated workflow-source App connection

Add an additive, Factory-owned singleton source connection with its own setup state, App identity metadata, repository allowlist, public-key digest, and private-key file under a distinct source secret path. Its manifest requests only `contents: read` and `metadata: read`, and installation-token issuance requests the same permission subset.

The source connection must have an App identity and key digest distinct from the ordinary target connection. Repository overlap is not inherently forbidden, but sharing the same identity or secret material is.

**Why:** GitHub enforces the read boundary independently of worker routing, and persisted role metadata supports restart-safe verification.

**Alternatives considered:**
- Reuse the target App but request a narrower source token. Rejected because the App installation itself remains write-capable on any selected source repository and a routing defect could request broader authority.
- Read from a local immutable checkout. Deferred because it adds artifact distribution, commit authenticity, refresh, and cleanup concerns and would not exercise the configured GitHub workflow source used by production.
- Embed workflow content in deployment configuration. Rejected because it bypasses current ref resolution, provenance, and reusable bundle behavior.

### 2. Split source and target providers in the worker harness

Change the harness dependency shape so `GithubRepositoryReader` receives a source credential provider while issue intake, governed output, exact artifact publication, and human approval publication receive the ordinary target provider. The merge worker remains on its existing merge provider.

Use separate generic parameters or small role-specific wrapper types so the compiler prevents accidentally passing a source provider to a write path. The source provider implements only credential resolution needed by the reader and must not be accepted by write-worker constructors.

**Why:** Type-level role separation reduces the chance of a later refactor reconnecting read credentials to write operations.

**Alternative considered:** Keep one generic provider and select by repository at runtime. Rejected because repository strings do not express the security role and runtime routing recreates the current singleton ambiguity.

### 3. Verify readiness before target intake

At each poll startup/tick boundary, load both persisted role records and verify:
1. the source installation covers `automation_settings.workflow_repository`;
2. the target installation covers `automation_settings.target_repository`;
3. source and target App identities and key digests differ;
4. the source token response contains no permission beyond contents-read and metadata-read.

Only then resolve the workflow commit and load the bundle. Any failure returns a typed, sanitized readiness error before `ready_issues` is called. There is no target-provider fallback for source reads.

**Why:** The ordering makes denial observable and proves that an unsafe source configuration cannot consume or mutate a target issue.

**Alternative considered:** Validate only during setup. Rejected because repository selections, installations, keys, or database rows can change after setup and across restart.

### 4. Preserve the existing blueprint provenance contract

Keep `WorkflowSource { repository, commit, path }`, referenced-file collection, bundle parsing, blueprint content digest, and Run-to-blueprint binding unchanged. Only the provider used to resolve and read the bundle changes. Existing Runs continue from their pinned blueprint without reaching back to a mutable source ref.

**Why:** The current immutable admission boundary is already tested and should not be weakened while splitting credentials.

### 5. Expose role-specific sanitized status

Extend authorized GitHub setup/health responses and Factory Floor presentation to list `workflow-source`, `target-publication`, and `merge` separately. Return readiness, App slug/identity label, installation presence, and repository coverage; never return tokens, private key contents, secret paths, or raw setup-state secrets.

Use a dedicated source setup route or an explicit server-validated role discriminator. Do not overload the target setup endpoint in a way that can overwrite the target connection.

**Why:** Operators need to verify exact repository coverage and distinguish a missing source credential from a publication failure.

### 6. Keep the migration additive and activation explicit

Add new tables/columns and repository methods without transforming or copying the existing ordinary connection. After deployment, existing factories remain safely not ready for remote workflow polling until a source App is explicitly configured. No automatic fallback or migration copies write-capable credentials into the source role.

**Why:** Automatic conversion would silently preserve the unsafe privilege coupling this change removes.

## Risks / Trade-offs

- **[Risk] Existing deployments stop polling after upgrade because no source connection exists.** → Gate rollout with explicit release notes and readiness checks; the safe behavior is fail-closed, and operators configure the source App before resuming intake.
- **[Risk] GitHub returns broader permissions than requested.** → Validate the token response permission map and reject the credential before repository reads or target intake.
- **[Risk] UI/API role confusion overwrites the wrong connection.** → Use role-specific storage methods, secret suffixes, setup-state binding, callback validation, and integration tests for cross-role replay and mismatch.
- **[Risk] Cached credentials outlive connection rotation.** → Key each role cache on its full persisted connection record and invalidate it when identity, installation, repository set, or key digest changes.
- **[Risk] Extra App setup increases operator burden.** → Present a short role-specific checklist and health view; accept the burden because it establishes an externally enforced least-privilege boundary.
- **[Trade-off] The first version supports GitHub-hosted workflow sources only.** → Keep the reader interface narrow so a future signed immutable-local adapter can be specified separately.

## Migration Plan

1. Land the additive storage migration, role-specific provider/setup code, worker routing, tests, and operator documentation with no live source connection.
2. Build and verify versioned images; back up the database and private state before applying the migration.
3. Deploy while intake is idle. The worker must report workflow-source not ready and must not query target issues.
4. Through an owner-authorized private Factory Floor session, create/install the read-only source App only on the workflow repository. Keep the ordinary target App limited to the target repository.
5. Verify sanitized role health, repository coverage, exact permission response, distinct identity/key digests, denied arbitrary source repositories, and denial of source-role writes.
6. Re-run the isolated #107 preflight and grant checks before labeling the issue or creating the single authorized Run.

Rollback keeps intake stopped, restores the pre-migration database backup, and restores the previous immutable image together. Migration 0023 is additive for forward rollout, but the previous binary enforces its exact migration set and therefore cannot boot against the retained 0023 ledger row. Preserve the protected source key for a later forward recovery; no credential is copied back to the target role. If application rollback would reintroduce singleton credential reuse, keep the worker stopped rather than resume unsafe polling.
