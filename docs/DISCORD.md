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

For `invalid`, inspect service-volume ownership and permissions, then rotate with a valid bot token. Do not copy tokens into logs, issue comments, SQL, workflow files, or support messages. Inaccessible destinations must be corrected in Discord or removed from the exact allowlist before retrying configuration.

A delivery retry reuses its stable run/node/attempt idempotency key. Delivery lineage records only the provider, connection, destination, request SHA-256, status, and Discord message ID.

## Rollback

Rollback with the documented immutable image-tag procedure. Keep the PostgreSQL database and `autofactum-state` volume intact. The lifecycle migration is additive and should not be reversed during an application rollback. Never delete `provider_deliveries` to roll back this feature. A deliberately disconnected credential must be explicitly reconfigured if service is restored later.
