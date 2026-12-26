# Self-hosted deployment

The supported bootstrap deployment is Docker Compose with PostgreSQL 17. The
API serves both the JSON API and Factory Floor UI. By default, only the API/UI
is published, and it binds to the host loopback interface. PostgreSQL is never
published to the host.

## First deployment

1. Copy the environment template and generate a database password:

   ```bash
   cp .env.example .env
   password=$(openssl rand -base64 36)
   sed -i "s|replace-with-a-long-random-secret|$password|" .env
   unset password
   chmod 600 .env
   ```

2. Build the immutable images, start only PostgreSQL and the state-volume
   initializer, and run the explicit migrator:

   ```bash
   docker compose build
   docker compose up -d postgres state-init --wait
   docker compose run --rm --no-deps \
     --entrypoint /usr/local/bin/autofactum-migrate api --plan
   ```

   Read the printed database name and pending migration list. Only after the
   separately authorized maintenance window, apply that exact target:

   ```bash
   docker compose run --rm --no-deps \
     --entrypoint /usr/local/bin/autofactum-migrate api --apply
   ```

   Then start the application and verify readiness:

   ```bash
   docker compose up -d --wait
   curl --fail http://127.0.0.1:8081/ready
   ```

3. Open <http://127.0.0.1:8081/> on the host. Use an SSH tunnel if access is
   needed from an administrator workstation:

   ```bash
   ssh -L 8081:127.0.0.1:8081 your-server
   ```

The API and worker never apply SQLx migrations. They verify the exact schema
set and refuse startup when a migration is pending, missing, or has checksum
drift. Only `/usr/local/bin/autofactum-migrate` may mutate the schema. The
worker waits for the ready API. Long-running services use
`restart: unless-stopped`, so Docker restores them after a host reboot.

## GitHub connection

Configure GitHub from the **GitHub connection** panel in Factory Floor. The
browser starts GitHub's App Manifest flow, returns to Autofactum, then prompts
for an installation and repository allowlist. No repository list, app ID, or
private-key path is supplied through startup arguments.

GitHub creates the App private key during setup. Autofactum stores it with mode
`0600` in the service-owned `autofactum-state` volume and stores only its
SHA-256 fingerprint in PostgreSQL. The key is never committed to the repository
or returned by the API. Tests generate ephemeral RSA keys at runtime.

Disconnecting removes the local key and connection record. Complete the
uninstall in GitHub using the link shown by Factory Floor if the App should also
lose its GitHub-side installation grant.

### Separate workflow-source identity

Factory Floor exposes three independent GitHub roles: **GitHub target
publication**, **GitHub workflow source**, and **GitHub merge identity**. The
workflow-source App must be private, installed only on the repositories that
hold workflow bundles, and granted exactly:

- Contents: read
- Metadata: read

Use **Create workflow source App** in Factory Floor. The manifest callback and
installation verification are server-side; the browser receives no private key,
token, setup secret, or filesystem path. Protected keys are written with mode
`0600` as content-addressed candidates beside
`/var/lib/autofactum/secrets/github-workflow-source-app.pem`. PostgreSQL stores
only App and installation metadata, repository coverage, and the selected key
digest. Reconnect writes the candidate first and atomically selects its digest,
so a crash or concurrent callback leaves either the complete prior connection
or a complete replacement—never mixed App metadata and key material. Unselected
candidates may remain after a failed callback and are safe because no database
record references them; reconnect/disconnect maintenance may remove them later. Keep the target-publication App limited to target repositories;
do not add workflow repositories to that write-capable installation.

The service `/ready` probe reports API/process availability separately from the
nested automation credential-role status. This permits restore and private App
onboarding to complete while credentials are absent. A nested automation status
of `not_ready` still keeps the worker in its guarded retry loop before issue
intake, comments, Run creation, or Run advancement; it is not permission to
process work. Saving automation settings never widens either App installation's
repository selection: choose target and workflow-source repositories explicitly
in their separate Factory Floor cards first.

Roll out migration 0023 and the matching image while intake is idle. Before
resuming polling, verify the workflow-source card is `ready`, covers the exact
configured workflow repository, the target-publication card covers the target
repository, and Factory Floor reports that the two roles use distinct Apps and protected keys. A
missing installation, missing repository, role collision, broader token
permission response, or unreadable key produces the sanitized readiness error
`GitHub workflow-source and target credential roles are not ready` before issue
intake or Run advancement.

Migration 0023 is additive and does not copy existing target or merge
credentials. For rollback, keep intake stopped and restore both the pre-migration
database backup and the previous immutable image; replace the database before
`pg_restore` rather than using an in-place `--clean` restore, because migration
0023 adds foreign-key dependencies absent from the older dump. The previous
binary enforces its exact migration set and must not be started against a database
whose ledger contains migration 0023. Preserve the protected source key for a later forward
recovery. Do not resume an older image if it would reuse the target App for
workflow reads; restore the newer image or keep the worker stopped. A lost state
volume requires **Rotate / reconnect** because PostgreSQL cannot reconstruct the
source private key.

## AI provider connections

For a self-hosted installation running beside OpenClaw, the preferred provider
is **OpenClaw A2A**. It uses the existing OpenClaw model login rather than a
separately billed OpenAI API key. Run the host-side preparation once:

```bash
export OPENCLAW_PROFILE='<gateway-profile>'
./scripts/configure-openclaw-a2a.sh prepare
```

Restart the OpenClaw Gateway, then connect Autofactum after the updated stack is
running:

```bash
export OPENCLAW_PROFILE='<gateway-profile>'
export AUTOFACUM_URL='http://<factory-floor-host>:<port>'
./scripts/configure-openclaw-a2a.sh connect
```

The preparation creates a dedicated `autofactum-runtime` agent with no tools,
a dedicated A2A peer token, and a socket proxy bound only to Docker's bridge
address. Autofactum never receives the Gateway owner token. The peer token is
stored with mode `0600`; PostgreSQL stores only its fingerprint. Factory Floor
shows connection readiness and supports rotation or disconnect through the
**OpenClaw** provider panel.

A2A execution is asynchronous. Autofactum submits each node with a deterministic
message ID, treats submitted or working task states as non-terminal, and polls
`GetTask` until the task completes or reaches the configured deadline. Replaying
the same run/node/attempt after a worker restart reuses that message ID and
reattaches to the existing OpenClaw task instead of starting another model turn.

OpenAI API keys remain available as an optional fallback from the **OpenAI**
provider panel. Autofactum verifies the credential, discovers available models,
and persists the selected model without requiring startup arguments. Rotation
and disconnect are handled from the same panel.

The API key is written with mode `0600` under the service-owned
`autofactum-state` volume. PostgreSQL stores only the provider name, API base
URL, selected model, and key fingerprint. The key is never returned by the API
or written to logs, events, images, or the database. Tests use ephemeral mock
credentials and never commit a key fixture.

Because the browser submits provider credentials to Autofactum, use HTTPS or an
otherwise fully trusted management network before configuring a production
credential.

## Network policy

`AUTOFACUM_BIND` defaults to `127.0.0.1:8081`. PostgreSQL has no
host port.

For access from a trusted local network, bind the API to the server's specific
LAN address rather than every interface, for example:

```dotenv
AUTOFACUM_BIND=192.168.1.20:8081
```

Autofactum does not yet include an authentication layer. Any client that can
reach this address can inspect runs and operate approval controls. Restrict
access with the host firewall and trusted-LAN policy. Do not use `0.0.0.0` or
publicly expose the service without an authenticated reverse proxy and an
explicit network-access review.

## Backup and restore

Create a PostgreSQL custom-format backup:

```bash
./scripts/backup.sh
```

The command prints the backup path. Files are created with owner-only
permissions under `backups/` by default. Copy backups to separate durable
storage and test restores regularly.

A restore replaces the current database contents. Take a fresh backup first,
then run:

```bash
./scripts/restore.sh backups/autofactum-YYYYMMDDTHHMMSSZ.dump --force
```

The script stops the API and worker, restores PostgreSQL with errors treated as
fatal, and restarts the application only after a successful restore.

## Factory ownership migration 0022

Migration 0022 adds one generated, enabled default Factory and materializes its
non-null owner on every operational table listed in
`crates/storage/factory-ownership-manifest.json`. `factories` and
`human_identities` remain installation-wide; Production Line, Discord, Run,
provider, approval, Automation, and evidence records are Factory-owned. This
change keeps a single live Factory. Disabled rows are test fixtures only and do
not authorize selection, routing, or a second live deployment.

Before any separately authorized live use, stop API and worker writers, verify
the Factory is idle, create and verify a backup, and rehearse against a restored
disposable copy. On that copy, run the packaged migrator, then run
`scripts/reconcile-default-factory.sql` twice and compare sanitized counts and
stable-key hashes. Never put credentials or raw payloads in reconciliation
evidence. Migration 0022 validates immutable trigger definitions and parent
paths and runs transactionally; an inconsistent default, trigger, connection,
or ownership path must leave SQLx version 21 and all schema changes rolled
back.

Ordinary API, canary, Docker-rehearsal, and worker startup against version 21
must fail without changing `_sqlx_migrations`. A missing, ambiguous, disabled,
or non-default live Factory also fails startup. Do not repair those conditions
with direct row edits. Inspect the copy, restore the verified backup when
needed, and require separate authorization before touching the live database.
A completed ownership migration has no destructive down path; rollback is the
verified pre-migration restore plus the prior immutable application image.

## Upgrade

Use an immutable commit or release value for `AUTOFACUM_IMAGE_TAG`:

```bash
git fetch origin
git checkout <release-or-commit>
# Set AUTOFACUM_IMAGE_TAG to the same immutable identifier in .env.
docker compose build
./scripts/backup.sh
docker compose stop api worker
docker compose up -d postgres state-init --wait
docker compose run --rm --no-deps \
  --entrypoint /usr/local/bin/autofactum-migrate api --plan
```

Verify the printed database and pending versions. Apply only to the verified
target in an authorized maintenance window:

```bash
docker compose run --rm --no-deps \
  --entrypoint /usr/local/bin/autofactum-migrate api --apply
docker compose up -d --wait
curl --fail http://127.0.0.1:8081/ready
```

Migrations follow expand/contract compatibility: a release must remain
compatible with the prior application version until rollback is no longer
needed.

## Rollback

1. Preserve the failed deployment logs and take a backup.
2. Check out the last known-good release or commit.
3. Restore its previous `AUTOFACUM_IMAGE_TAG` in `.env`.
4. Run:

   ```bash
   docker compose up -d --no-build --wait
   curl --fail http://127.0.0.1:8081/ready
   ```

If the failed release included a migration that is not backward-compatible, do
not start the old application against the new schema. Restore the pre-upgrade
backup first. Destructive schema rollback is never automatic.

## Verification

`scripts/smoke-deployment.sh` creates an isolated project and volume, builds
the images, applies migrations, confirms PostgreSQL is not published, checks
restart behavior, performs a backup/restore round trip, exercises image-tag
rollback, and removes the test environment.

## Automation worker

Factory Floor owns the issue-to-PR automation settings. Configure the separate
workflow-source and target-publication identities first. In **Automation**, select
the target repository from the target identity, the workflow repository from the
source identity, and the bundle-relative workflow
path, and a Git reference. The worker resolves that reference to an immutable
commit before creating a run and stores the complete resolved bundle with the
run's blueprint version.

Issues are imported only when they carry the `autofactum:ready` label. Node
outputs are validated against their declared JSON Schemas before becoming
available downstream. OpenClaw A2A nodes reuse deterministic message IDs,
script nodes run in the secret-free `script-runner` service without network
access, and governed writes use their declared approval policy. Manual policies
pause for an exact-digest decision in Factory Floor. A
`github.pull-request-review` policy creates the idempotent PR first and waits on
GitHub for the configured number of approvals, exact head SHA, draft policy, and
optional passing check runs; Factory Floor displays that gate but cannot approve
it locally.

The generated GitHub App manifest requests read-only **Checks** permission so
workflows may enable `requireStatusChecks`. Existing Apps must be granted that
additional repository permission in GitHub before activating a workflow that
requires checks. Installation tokens otherwise continue to use the App's granted
permissions, and core issue/PR operation does not depend on Checks access.

Set `FACTORY_FLOOR_BASE_URL` in the local ignored deployment environment to the
operator-reachable Factory Floor origin so the idempotent issue comment links
to the correct run. Do not commit deployment addresses or credentials.

## Discord approval gate recovery

Discord-backed approval gates require a ready Discord connection, an exact allowlisted destination, and at least one active provider-verified human identity link in that connection and guild. Operators should confirm these through Factory Floor before starting a gate.

A gate with `identity_not_active`, `pull_request_author`, `pull_request_author_unverified`, or a stale-head mismatch remains waiting. Repair or reverify the durable link, or update the Production Line subject through a new reviewed run; never edit an attestation or database row manually. A `delivery_outcome_uncertain` gate must be reconciled against Discord before any retry because the original send may have succeeded.

Migration 0014 is additive. Application rollback may deploy the prior immutable image while retaining PostgreSQL; do not delete gate, watch, interaction, delivery, or attestation rows. Older images ignore the new evidence but do not make it authoritative. Discord approval never grants merge authority; the separately configured merge executor must still perform its final exact-head and checks validation.

## GitHub merge identity

Configure merging separately from the ordinary GitHub automation connection in Factory Floor under **GitHub merge identity**. Create a dedicated GitHub App, install it only on repositories Autofactum may merge, and grant only:

- Checks: read
- Contents: write
- Metadata: read
- Pull requests: write

Use **Create merge App** in Factory Floor. Autofactum posts an exact-permission GitHub App manifest, receives the generated private key only through the server-side manifest callback, verifies the App and installation, and then asks the operator to select from installation-derived repositories. The key never enters browser JavaScript, API JSON, logs, events, or PostgreSQL. It is written atomically to `/var/lib/autofactum/secrets/github-merge-app.pem` with mode `0600`; PostgreSQL stores only metadata, the provider subject, and a SHA-256 fingerprint. The setup rejects the ordinary automation App identity. Rotation keeps the active merge connection until the candidate is fully verified and selected. Disconnect removes active and pending protected keys and prevents new merges without deleting historical executions. The legacy authenticated `PUT /v1/github/merge-settings` endpoint remains recovery-only and is not exposed by Factory Floor.

A normal database backup/restore on the same deployment retains the Docker state volume and verifies against the existing key. A fresh deployment or lost state volume cannot reconstruct private keys from PostgreSQL; restore the database, then use **Rotate / reconnect** to create a new merge App connection. Never place a merge PEM in a database dump. Migration 0016 adds only expiring setup state and candidate metadata; application rollback must preserve those rows and protected files until an operator reconnects or disconnects.

The merge identity must be distinct from the approving human and from the pull-request author. A `github.merge` node binds the approval attestation, repository, pull request, and exact 40-character head SHA. Immediately before submission the worker reloads the attestation, identity links, pull request, draft state, and required checks. Any mismatch fails closed.

A provider timeout after submission is treated as an uncertain outcome. The worker records that state and reconciles using read-only pull-request state; it never blindly submits a second merge request. Operators can inspect expected/observed heads, attestation, request/receipt identifiers, merge commit, mismatch reason, and timestamps in Factory Floor. If GitHub cannot prove that the exact head merged, keep the execution failed or uncertain and investigate provider state before retrying with a new governed run.

Application rollback preserves migration 15, attestations, merge reservations, and receipts. Rolling back Autofactum cannot undo a merge already accepted by GitHub. Revert the merged commit through the normal protected GitHub process when source rollback is required.

## Factory Floor frontend assets

Factory Floor and Discord operations are routes in one React, strict TypeScript, and Vite application. The production Docker build runs `npm ci` from the committed lockfile, executes the Vite production build, and copies only the generated immutable assets into `/opt/autofactum/ui` in the API image. The runtime image contains neither Node.js nor `node_modules`. A missing frontend build output fails the image build rather than falling back to stale embedded HTML.

Axum serves hashed files under `/assets/` and the SPA entry point for application routes such as `/` and `/discord`, including direct refreshes. Explicit `/health`, `/ready`, and `/v1/*` routes take precedence; unknown API routes and missing assets return `404` rather than the SPA. The development Vite proxy is local-only and does not add permissive production CORS behavior.

Frontend rollback uses the same immutable `AUTOFACUM_IMAGE_TAG` procedure as the API because the matching UI assets are packaged in that image. Keep PostgreSQL and `autofactum-state` intact. After rollback, verify `/ready`, load `/discord` directly, and confirm the entry point references a resolvable hashed asset.

## Factory Discord approval destination

The portable issue-to-PR workflow never contains deployment Discord IDs. Configure the exact approval destination in **Factory Floor → Automation** after the Discord connection is ready and its guild/channel/thread is allowlisted. The API accepts only a currently ready connection and an exact allowlisted destination, persists identifiers only, and returns no bot token or credential material.

New governed issue runs receive the saved scope only when their pinned workflow declares the `approvalScope` input. Existing runs retain their original input and digest when settings change. A disconnected, invalid, or removed destination prevents creation of a new scoped run; repair the Discord connection or select another allowlisted destination before retrying. Clearing the selector stores an explicit not-configured state.

Migration 0018 is additive and survives ordinary image rollback. Database backup/restore preserves the selected identifiers, while the Discord token remains in the protected state volume and must still match its stored fingerprint. After restore, verify both `/ready` and `/v1/automation/settings` before enabling issue intake.

## Production Line persistence

Production Line identities, mutable drafts, and immutable published versions are stored in PostgreSQL. Draft updates require the current positive revision; stale or concurrent writers receive a conflict and change nothing. Publication validates through the v1alpha1 schema contract, stores canonical JSON with its exact SHA-256 digest, and assigns the next per-line version transactionally. Publishing the same unchanged draft revision is idempotent.

Published version rows are append-only. PostgreSQL rejects direct `UPDATE` and `DELETE` operations in addition to the application exposing no mutation method. Future executions may bind only to a published version; current Blueprint runs remain unchanged until the later execution slice.

The existing custom-format database backup includes line identities, drafts, versions, constraints, digests, and the immutability trigger. Restore stops application writers before replacing database contents. Migration 0017 is expand-only, so an immutable-image application rollback retains all Production Line rows and older images simply ignore the additive tables. Never remove published history as part of routine rollback.
