# Discord connection operations

Discord is an optional delivery provider. An installation with no Discord connection remains ready.

## Configure

Open `/discord` in Factory Floor on the trusted management network. Choose a connection name, enter the bot token in the masked field, and add one or more exact destinations. Each destination consists of a guild ID, channel ID, and optional thread ID. Channel access does not authorize sibling channels or arbitrary threads.

Autofactum verifies that the credential belongs to a bot and verifies each configured channel or thread before writing the token. PostgreSQL stores the application ID, allowlist, lifecycle state, and SHA-256 token fingerprint. The raw token is stored only as `/var/lib/autofactum/secrets/discord-<connection>-bot-token` with mode `0600` in the service-owned volume.

Use HTTPS or an otherwise trusted management network. Factory Floor does not currently provide its own authentication layer.

## Status

Factory Floor reports:

- `not_configured`: no connection has been created.
- `ready`: metadata and the protected secret agree.
- `invalid`: the protected secret is missing, changed, or inconsistent.
- `rotating`: replacement is in progress.
- `disconnected`: the operator removed the local credential.

An invalid configured connection is unavailable to workers. Not configured and disconnected connections do not make the global deployment readiness check fail.

## Rotate

Enter the replacement token and complete destination allowlist, then choose **Verify and rotate**. Autofactum verifies the replacement before atomically replacing the protected file and persisted fingerprint. If verification or persistence fails, the previous credential and metadata remain authoritative.

## Disconnect

Choose **Disconnect** and confirm the prompt. Autofactum removes the protected token and revokes readiness. Historical provider delivery rows remain available from the run lineage API and Factory Floor.

## Failure recovery

For `invalid`, inspect service-volume ownership and permissions, then rotate with a valid bot token. Disconnect commits database revocation before deleting the canonical secret while holding a Factory/connection advisory lock. API startup takes the same lock and removes only an unambiguous leftover from a committed disconnect; a credential row preserves the file, while missing or conflicting lifecycle metadata fails startup without deleting it. Do not manually remove an ambiguous file or bypass the startup refusal; reconcile the database and secret-volume copy first. Do not copy tokens into logs, issue comments, SQL, workflow files, or support messages. Inaccessible destinations must be corrected in Discord or removed from the exact allowlist before retrying configuration.

A delivery retry reuses its stable run/node/attempt idempotency key. Delivery lineage records only the provider, connection, destination, request SHA-256, status, and Discord message ID.

## Rollback

Rollback with the documented immutable image-tag procedure. Keep the PostgreSQL database and `autofactum-state` volume intact. The lifecycle migration is additive and should not be reversed during an application rollback. Never delete `provider_deliveries` to roll back this feature. A deliberately disconnected credential must be explicitly reconfigured if service is restored later.

## Trusted human identities

An operator creates an internal human identity and supplies an immutable Discord user ID, connection, and guild. Autofactum resolves that exact guild member through the configured bot. Trust becomes active only when Discord returns the same immutable ID and does not classify the account as a bot or system identity.

Display names, nicknames, avatars, issue text, workflow input, message content, and ordinary request-body actor fields are never authorization keys. Verification provenance, connection, guild, timestamp, lifecycle state, and immutable provider subject are persisted. Existing pre-migration links remain `verification_required` until explicitly reverified.

Revocation immediately makes a link ineligible while preserving history. Reverification obtains fresh provider evidence. A revoked link is never restored by polling; reactivation requires an explicit management operation.

## Exact-message reaction polling

A trusted controller registers a reaction watch with an exact connection, allowlisted guild/channel/optional-thread destination, and immutable message ID. Registration verifies the message and seeds ✅ and ❌ through Discord REST. No public webhook or Gateway session is used.

The worker rechecks the allowlist and exact message, paginates reacting users for both emoji, and records each tuple of connection, message ID, emoji, and immutable Discord user ID once. PostgreSQL uniqueness makes polling safe across retries, concurrent workers, and restarts.

Only an active provider-verified link produces a trusted interaction. Unlinked, revoked, bot, system, bridge, webhook, and automation identities produce sanitized non-secret outcomes. The bot's own seeded reactions are ignored as automation.

This layer records provider evidence only. It does not satisfy `gate.human-approval`, create an approval attestation, resume a Production Line, or execute a merge.

Credentials, authorization headers, message content, mutable profile fields, and raw Discord response bodies must never enter events or logs. Diagnostics use sanitized outcomes such as `trusted`, `unlinked`, `revoked`, `provider_automation`, `destination_not_allowed`, and `message_rejected`.

Migration 0013 is additive and must not be reversed during application rollback. Do not delete identity, verification, watch, delivery, or interaction rows. Historical evidence remains non-authoritative to older application versions.

## Factory approval destination

Factory's standard delivery workflow receives its Discord scope from deployment-owned Automation settings rather than hardcoded workflow content. Factory Floor offers only ready connections and their exact allowlisted destinations. Saving revalidates the selection, and governed issue intake revalidates again before creating a new scoped run. Existing runs keep their pinned input even if the deployment selection later changes.

This setting stores only connection and destination identifiers. The bot token remains in the protected service volume. A stale saved selection is shown as invalid and cannot authorize a new run until an operator selects a ready allowlisted destination or clears the scope.

## Discord-backed human approval gates

A `gate.human-approval` node may reference the configured Discord connection and one exact allowlisted guild/channel/optional-thread destination. The worker persists a canonical subject containing the run, node, policy version, action digest, and, for pull requests, repository, pull-request number, and expected head SHA. It sends one approval message, seeds ✅ and ❌ reactions, and binds the reaction watch to that exact message and subject.

A reaction is eligible only after the Discord adapter has verified the immutable account as non-bot/non-system and a durable, active, provider-verified identity link for the same connection and guild is read back from PostgreSQL. Workflow input, message content, usernames, and inbound chat metadata are never identity authority. Revoked or changed links leave the gate waiting and record a sanitized mismatch.

Before accepting a pull-request decision, the worker reloads GitHub state and requires the exact expected head, an open non-draft pull request, and an eligible distinct human. A verified human PR author cannot approve their own change; an unverified human author fails closed. Duplicate reactions and worker retries produce at most one immutable attestation and one run transition.

A rejected decision fails the gate and run. An approved decision resumes the run, but does **not** merge the pull request. Merge remains a separate executor with its own identity, exact-head revalidation, checks policy, and idempotent receipt.

If a worker crashes after reserving a Discord delivery but before persisting its receipt, Autofactum records `delivery_outcome_uncertain` and does not resend automatically. Resolve the uncertain provider state before retrying to avoid duplicate approval requests.

## Frontend route

Discord operations are served by the shared Factory Floor React application at `/discord`. Direct navigation and browser refresh return the SPA entry point, while all credential verification and storage remain server-side through the existing same-origin `/v1/discord/*` API. The bot token remains only in component memory until submission; the application does not write it to browser storage. The legacy embedded Discord HTML page is not maintained in parallel.
