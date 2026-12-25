use std::{
    collections::BTreeSet,
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
};

use autofactum_storage::PgRunRepository;
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Acquire, PgPool, Postgres, Row, pool::PoolConnection};
use thiserror::Error;

const DISCORD_API_ORIGIN: &str = "https://discord.com/api/v10";

#[derive(Clone)]
pub struct DiscordCredential(String);

impl DiscordCredential {
    fn new(value: String) -> Result<Self, DiscordError> {
        if value.trim().is_empty() {
            return Err(DiscordError::EmptyCredential);
        }
        Ok(Self(value))
    }

    fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for DiscordCredential {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("DiscordCredential([REDACTED])")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct MessageDestination {
    pub guild_id: String,
    pub channel_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

impl MessageDestination {
    fn validate(&self) -> Result<(), DiscordError> {
        snowflake(&self.guild_id)?;
        snowflake(&self.channel_id)?;
        if let Some(thread_id) = self.thread_id.as_deref() {
            snowflake(thread_id)?;
        }
        Ok(())
    }

    fn target_id(&self) -> &str {
        self.thread_id.as_deref().unwrap_or(&self.channel_id)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendMessageRequest {
    pub destination: MessageDestination,
    pub content: String,
    pub reply_to_message_id: Option<String>,
    pub idempotency_key: String,
}

impl SendMessageRequest {
    fn validate(&self) -> Result<(), DiscordError> {
        self.destination.validate()?;
        if self.content.is_empty() || self.content.chars().count() > 2_000 {
            return Err(DiscordError::InvalidMessage);
        }
        if self.idempotency_key.trim().is_empty() {
            return Err(DiscordError::InvalidMessage);
        }
        if let Some(message_id) = self.reply_to_message_id.as_deref() {
            snowflake(message_id)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageReceipt {
    pub provider: &'static str,
    pub provider_message_id: String,
}

#[allow(async_fn_in_trait)]
pub trait MessageDeliveryPort: Send + Sync {
    async fn send_message(
        &self,
        credential: &DiscordCredential,
        request: &SendMessageRequest,
    ) -> Result<MessageReceipt, DiscordError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDiscordApplication {
    pub application_id: String,
    pub public_key: [u8; 32],
}

#[allow(async_fn_in_trait)]
pub trait DiscordControlPort: Send + Sync {
    async fn verify_credential(
        &self,
        credential: &DiscordCredential,
    ) -> Result<VerifiedDiscordApplication, DiscordError>;

    async fn verify_destination(
        &self,
        credential: &DiscordCredential,
        destination: &MessageDestination,
    ) -> Result<(), DiscordError>;
}

#[derive(Clone)]
pub struct HttpDiscordApi {
    client: Client,
    base_url: String,
}

impl HttpDiscordApi {
    pub fn new() -> Result<Self, DiscordError> {
        Ok(Self {
            client: Client::builder()
                .user_agent("autofactum/0.1")
                .build()
                .map_err(|_| DiscordError::Http)?,
            base_url: DISCORD_API_ORIGIN.into(),
        })
    }

    #[cfg(test)]
    fn with_base_url(base_url: String) -> Result<Self, DiscordError> {
        Ok(Self {
            client: Client::builder()
                .user_agent("autofactum/0.1")
                .build()
                .map_err(|_| DiscordError::Http)?,
            base_url,
        })
    }

    async fn get<T: for<'de> Deserialize<'de>>(
        &self,
        credential: &DiscordCredential,
        path: &str,
    ) -> Result<T, DiscordError> {
        let response = self
            .client
            .get(format!("{}{path}", self.base_url.trim_end_matches('/')))
            .header("authorization", format!("Bot {}", credential.expose()))
            .send()
            .await
            .map_err(|_| DiscordError::Http)?;
        decode_response(response).await
    }
}

impl DiscordControlPort for HttpDiscordApi {
    async fn verify_credential(
        &self,
        credential: &DiscordCredential,
    ) -> Result<VerifiedDiscordApplication, DiscordError> {
        let user: CurrentUser = self.get(credential, "/users/@me").await?;
        if !user.bot {
            return Err(DiscordError::CredentialRejected);
        }
        let application: CurrentApplication =
            self.get(credential, "/oauth2/applications/@me").await?;
        snowflake(&application.id)?;
        Ok(VerifiedDiscordApplication {
            application_id: application.id,
            public_key: decode_public_key(&application.verify_key)?,
        })
    }

    async fn verify_destination(
        &self,
        credential: &DiscordCredential,
        destination: &MessageDestination,
    ) -> Result<(), DiscordError> {
        destination.validate()?;
        let channel: DiscordChannel = self
            .get(credential, &format!("/channels/{}", destination.channel_id))
            .await?;
        if channel.id != destination.channel_id
            || channel.guild_id.as_deref() != Some(destination.guild_id.as_str())
            || !matches!(channel.kind, 0 | 5 | 15 | 16)
        {
            return Err(DiscordError::DestinationRejected);
        }

        if let Some(thread_id) = destination.thread_id.as_deref() {
            let thread: DiscordChannel = self
                .get(credential, &format!("/channels/{thread_id}"))
                .await?;
            if thread.id != thread_id
                || thread.guild_id.as_deref() != Some(destination.guild_id.as_str())
                || thread.parent_id.as_deref() != Some(destination.channel_id.as_str())
                || !matches!(thread.kind, 10..=12)
            {
                return Err(DiscordError::DestinationRejected);
            }
        } else if matches!(channel.kind, 15 | 16) {
            return Err(DiscordError::DestinationRejected);
        }
        Ok(())
    }
}

impl MessageDeliveryPort for HttpDiscordApi {
    async fn send_message(
        &self,
        credential: &DiscordCredential,
        request: &SendMessageRequest,
    ) -> Result<MessageReceipt, DiscordError> {
        request.validate()?;
        let nonce = stable_nonce(&request.idempotency_key);
        let mut body = serde_json::json!({
            "content": request.content,
            "nonce": nonce,
            "enforce_nonce": true,
            "allowed_mentions": {"parse": []},
        });
        if let Some(message_id) = request.reply_to_message_id.as_deref() {
            body["message_reference"] = serde_json::json!({
                "message_id": message_id,
                "channel_id": request.destination.target_id(),
                "guild_id": request.destination.guild_id,
                "fail_if_not_exists": true,
            });
        }
        let response = self
            .client
            .post(format!(
                "{}/channels/{}/messages",
                self.base_url.trim_end_matches('/'),
                request.destination.target_id()
            ))
            .header("authorization", format!("Bot {}", credential.expose()))
            .json(&body)
            .send()
            .await
            .map_err(|_| DiscordError::Http)?;
        let message: CreatedMessage = decode_response(response).await?;
        snowflake(&message.id)?;
        Ok(MessageReceipt {
            provider: "discord",
            provider_message_id: message.id,
        })
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionStatus {
    Ready,
    Invalid,
    NotConfigured,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DiscordConnectionSettings {
    pub id: String,
    pub status: ConnectionStatus,
    pub application_id: Option<String>,
    pub destinations: Vec<MessageDestination>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigureDiscordConnection {
    pub bot_token: String,
    pub destinations: Vec<MessageDestination>,
}

#[derive(Clone)]
pub struct DiscordConnectionService<A> {
    pool: PgPool,
    repository: PgRunRepository,
    api: A,
    secret_directory: PathBuf,
}

impl<A: DiscordControlPort> DiscordConnectionService<A> {
    #[must_use]
    pub fn new(pool: PgPool, api: A, secret_directory: PathBuf) -> Self {
        let repository = PgRunRepository::new(pool.clone());
        Self::new_with_repository(pool, api, secret_directory, repository)
    }

    #[must_use]
    pub fn new_with_repository(
        pool: PgPool,
        api: A,
        secret_directory: PathBuf,
        repository: PgRunRepository,
    ) -> Self {
        Self {
            pool,
            repository,
            api,
            secret_directory,
        }
    }

    pub async fn configure(
        &self,
        connection_id: &str,
        configuration: ConfigureDiscordConnection,
    ) -> Result<DiscordConnectionSettings, DiscordError> {
        validate_connection_id(connection_id)?;
        if configuration.destinations.is_empty() {
            return Err(DiscordError::EmptyDestinationAllowlist);
        }
        let destinations = configuration
            .destinations
            .into_iter()
            .collect::<BTreeSet<_>>();
        if destinations.is_empty() {
            return Err(DiscordError::EmptyDestinationAllowlist);
        }
        let credential = DiscordCredential::new(configuration.bot_token)?;
        let application = self.api.verify_credential(&credential).await?;
        for destination in &destinations {
            destination.validate()?;
            self.api
                .verify_destination(&credential, destination)
                .await?;
        }

        let fingerprint: [u8; 32] = Sha256::digest(credential.expose().as_bytes()).into();
        let factory_id = self.factory_id().await?;
        let mut database = self.lock_connection(factory_id, connection_id).await?;
        let secret_path = self.secret_path(connection_id);
        let staged_path = self.staged_secret_path(connection_id);
        self.reconcile_staged_secret_locked(&mut database, factory_id, connection_id)
            .await?;
        write_secret_atomically(&staged_path, credential.expose().as_bytes())?;
        if let Err(error) = self
            .persist_configuration(
                &mut database,
                factory_id,
                connection_id,
                &application,
                &fingerprint,
                &destinations,
            )
            .await
        {
            // Preserve the staged secret: a commit error can be ambiguous after
            // PostgreSQL accepted the transaction. Startup or the next retry
            // reconciles it against the committed fingerprint.
            let close = database.close().await.map_err(DiscordError::Database);
            close?;
            return Err(error);
        }
        let promote = promote_secret(&staged_path, &secret_path);
        let close = database.close().await.map_err(DiscordError::Database);
        promote?;
        close?;
        self.settings(connection_id).await
    }

    async fn persist_configuration(
        &self,
        database: &mut PoolConnection<Postgres>,
        factory_id: uuid::Uuid,
        connection_id: &str,
        application: &VerifiedDiscordApplication,
        fingerprint: &[u8; 32],
        destinations: &BTreeSet<MessageDestination>,
    ) -> Result<(), DiscordError> {
        let mut transaction = database.begin().await?;
        sqlx::query(
            "INSERT INTO discord_connection_lifecycle
                (connection_id, status, quarantine_reason, factory_id)
             VALUES ($1, 'ready', NULL, $2)
             ON CONFLICT (factory_id, connection_id) DO UPDATE SET
                status = 'ready', quarantine_reason = NULL, updated_at = now()",
        )
        .bind(connection_id)
        .bind(factory_id)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            "INSERT INTO discord_connections
                (id, application_id, public_key, bot_token_sha256, factory_id)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (factory_id, id) DO UPDATE SET
                application_id = EXCLUDED.application_id,
                public_key = EXCLUDED.public_key,
                bot_token_sha256 = EXCLUDED.bot_token_sha256,
                updated_at = now()",
        )
        .bind(connection_id)
        .bind(&application.application_id)
        .bind(application.public_key.as_slice())
        .bind(fingerprint.as_slice())
        .bind(factory_id)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            "DELETE FROM discord_connection_destinations
             WHERE factory_id = $1 AND connection_id = $2",
        )
        .bind(factory_id)
        .bind(connection_id)
        .execute(&mut *transaction)
        .await?;
        for destination in destinations {
            sqlx::query(
                "INSERT INTO discord_connection_destinations
                    (connection_id, guild_id, channel_id, thread_id, factory_id)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(connection_id)
            .bind(&destination.guild_id)
            .bind(&destination.channel_id)
            .bind(destination.thread_id.as_deref().unwrap_or(""))
            .bind(factory_id)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    pub async fn settings(
        &self,
        connection_id: &str,
    ) -> Result<DiscordConnectionSettings, DiscordError> {
        validate_connection_id(connection_id)?;
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "SELECT application_id, bot_token_sha256
             FROM discord_connections WHERE factory_id = $1 AND id = $2",
        )
        .bind(factory_id)
        .bind(connection_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(DiscordConnectionSettings {
                id: connection_id.into(),
                status: ConnectionStatus::NotConfigured,
                application_id: None,
                destinations: Vec::new(),
            });
        };
        let application_id: String = row.try_get("application_id")?;
        let expected: Vec<u8> = row.try_get("bot_token_sha256")?;
        let destinations = self.load_destinations(connection_id).await?;
        let status = match std::fs::read(self.secret_path(connection_id)) {
            Ok(secret)
                if expected.as_slice() == <[u8; 32]>::from(Sha256::digest(&secret)).as_slice() =>
            {
                ConnectionStatus::Ready
            }
            _ => ConnectionStatus::Invalid,
        };
        Ok(DiscordConnectionSettings {
            id: connection_id.into(),
            status,
            application_id: Some(application_id),
            destinations,
        })
    }

    pub async fn credential(&self, connection_id: &str) -> Result<DiscordCredential, DiscordError> {
        let settings = self.settings(connection_id).await?;
        match settings.status {
            ConnectionStatus::Ready => {}
            ConnectionStatus::NotConfigured => return Err(DiscordError::NotConfigured),
            ConnectionStatus::Invalid => return Err(DiscordError::InvalidStoredCredential),
        }
        let value = std::fs::read_to_string(self.secret_path(connection_id))
            .map_err(|_| DiscordError::SecretStorage)?;
        DiscordCredential::new(value)
    }

    pub async fn destination_allowed(
        &self,
        connection_id: &str,
        destination: &MessageDestination,
    ) -> Result<bool, DiscordError> {
        validate_connection_id(connection_id)?;
        destination.validate()?;
        let factory_id = self.factory_id().await?;
        let allowed: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM discord_connection_destinations
                WHERE factory_id = $1 AND connection_id = $2 AND guild_id = $3
                  AND channel_id = $4 AND thread_id = $5
             )",
        )
        .bind(factory_id)
        .bind(connection_id)
        .bind(&destination.guild_id)
        .bind(&destination.channel_id)
        .bind(destination.thread_id.as_deref().unwrap_or(""))
        .fetch_one(&self.pool)
        .await?;
        Ok(allowed)
    }

    pub async fn disconnect(&self, connection_id: &str) -> Result<(), DiscordError> {
        validate_connection_id(connection_id)?;
        let factory_id = self.factory_id().await?;
        let mut database = self.lock_connection(factory_id, connection_id).await?;
        let result = async {
            let mut transaction = database.begin().await?;
            sqlx::query(
                "DELETE FROM discord_connection_destinations
                 WHERE factory_id = $1 AND connection_id = $2",
            )
            .bind(factory_id)
            .bind(connection_id)
            .execute(&mut *transaction)
            .await?;
            sqlx::query("DELETE FROM discord_connections WHERE factory_id = $1 AND id = $2")
                .bind(factory_id)
                .bind(connection_id)
                .execute(&mut *transaction)
                .await?;
            sqlx::query(
                "INSERT INTO discord_connection_lifecycle
                    (connection_id, status, quarantine_reason, factory_id)
                 VALUES ($1, 'disconnected', NULL, $2)
                 ON CONFLICT (factory_id, connection_id) DO UPDATE SET
                    status = 'disconnected', quarantine_reason = NULL, updated_at = now()",
            )
            .bind(connection_id)
            .bind(factory_id)
            .execute(&mut *transaction)
            .await?;
            transaction.commit().await?;
            remove_secret_idempotently(&self.secret_path(connection_id))?;
            remove_secret_idempotently(&self.staged_secret_path(connection_id))?;
            remove_secret_idempotently(
                &self.staged_secret_path(connection_id).with_extension("tmp"),
            )
        }
        .await;
        let close = database.close().await.map_err(DiscordError::Database);
        result?;
        close
    }

    /// Removes canonical secrets left by a process that stopped after a
    /// disconnect committed. Every file is inspected while holding the same
    /// session advisory lock used by configure, rotate, and disconnect.
    pub async fn reconcile_disconnected_secrets(&self) -> Result<(), DiscordError> {
        let factory_id = self.factory_id().await?;
        let entries = match std::fs::read_dir(&self.secret_directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(_) => return Err(DiscordError::SecretStorage),
        };

        let mut connection_ids = BTreeSet::new();
        for entry in entries {
            let entry = entry.map_err(|_| DiscordError::SecretStorage)?;
            if !entry
                .file_type()
                .map_err(|_| DiscordError::SecretStorage)?
                .is_file()
            {
                continue;
            }
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| DiscordError::SecretStorage)?;
            let Some(connection_id) = name.strip_prefix("discord-").and_then(|name| {
                name.strip_suffix("-bot-token.staged")
                    .or_else(|| name.strip_suffix("-bot-token.tmp"))
                    .or_else(|| name.strip_suffix("-bot-token"))
            }) else {
                continue;
            };
            if connection_id.is_empty() {
                return Err(DiscordError::AmbiguousSecretState);
            }
            connection_ids.insert(connection_id.to_owned());
        }

        for connection_id in connection_ids {
            let mut database = self.lock_connection(factory_id, &connection_id).await?;
            let result = async {
                let staged_path = self.staged_secret_path(&connection_id);
                let temporary_path = staged_path.with_extension("tmp");
                remove_secret_idempotently(&temporary_path)?;
                let row = sqlx::query(
                    "SELECT lifecycle.status, lifecycle.quarantine_reason,
                            (credentials.id IS NOT NULL) AS has_credentials,
                            credentials.bot_token_sha256
                     FROM discord_connection_lifecycle AS lifecycle
                     LEFT JOIN discord_connections AS credentials
                       ON credentials.factory_id = lifecycle.factory_id
                      AND credentials.id = lifecycle.connection_id
                     WHERE lifecycle.factory_id = $1 AND lifecycle.connection_id = $2",
                )
                .bind(factory_id)
                .bind(&connection_id)
                .fetch_optional(&mut *database)
                .await?;

                self.reconcile_staged_secret_locked(&mut database, factory_id, &connection_id)
                    .await?;

                match row {
                    Some(row) if row.try_get::<bool, _>("has_credentials")? => Ok(()),
                    Some(row)
                        if row.try_get::<String, _>("status")? == "disconnected"
                            && row
                                .try_get::<Option<String>, _>("quarantine_reason")?
                                .is_none() =>
                    {
                        remove_secret_idempotently(&self.secret_path(&connection_id))?;
                        remove_secret_idempotently(&staged_path)
                    }
                    None if !self.secret_path(&connection_id).exists()
                        && !staged_path.exists()
                        && !temporary_path.exists() =>
                    {
                        Ok(())
                    }
                    _ => Err(DiscordError::AmbiguousSecretState),
                }
            }
            .await;
            let close = database.close().await.map_err(DiscordError::Database);
            result?;
            close?;
        }
        Ok(())
    }

    async fn load_destinations(
        &self,
        connection_id: &str,
    ) -> Result<Vec<MessageDestination>, DiscordError> {
        let factory_id = self.factory_id().await?;
        let rows = sqlx::query(
            "SELECT guild_id, channel_id, thread_id
             FROM discord_connection_destinations
             WHERE factory_id = $1 AND connection_id = $2
             ORDER BY guild_id, channel_id, thread_id",
        )
        .bind(factory_id)
        .bind(connection_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let thread_id: String = row.try_get("thread_id")?;
                Ok(MessageDestination {
                    guild_id: row.try_get("guild_id")?,
                    channel_id: row.try_get("channel_id")?,
                    thread_id: (!thread_id.is_empty()).then_some(thread_id),
                })
            })
            .collect()
    }

    async fn lock_connection(
        &self,
        factory_id: uuid::Uuid,
        connection_id: &str,
    ) -> Result<PoolConnection<Postgres>, DiscordError> {
        let mut database = self.pool.acquire().await?;
        // Cancellation must close this physical session instead of returning a
        // still-advisory-locked connection to the pool.
        database.close_on_drop();
        sqlx::query(
            "SELECT pg_advisory_lock(
                hashtextextended($1::text || ':' || $2, 0)
             )",
        )
        .bind(factory_id)
        .bind(connection_id)
        .execute(&mut *database)
        .await?;
        Ok(database)
    }

    async fn reconcile_staged_secret_locked(
        &self,
        database: &mut PoolConnection<Postgres>,
        factory_id: uuid::Uuid,
        connection_id: &str,
    ) -> Result<(), DiscordError> {
        let staged_path = self.staged_secret_path(connection_id);
        if !staged_path.exists() {
            return Ok(());
        }
        let row = sqlx::query(
            "SELECT lifecycle.status, lifecycle.quarantine_reason,
                    credentials.bot_token_sha256
             FROM discord_connection_lifecycle AS lifecycle
             JOIN discord_connections AS credentials
               ON credentials.factory_id = lifecycle.factory_id
              AND credentials.id = lifecycle.connection_id
             WHERE lifecycle.factory_id = $1 AND lifecycle.connection_id = $2",
        )
        .bind(factory_id)
        .bind(connection_id)
        .fetch_optional(&mut **database)
        .await?;
        let promote = match row {
            Some(row)
                if row.try_get::<String, _>("status")? == "ready"
                    && row
                        .try_get::<Option<String>, _>("quarantine_reason")?
                        .is_none() =>
            {
                let expected: Vec<u8> = row.try_get("bot_token_sha256")?;
                let staged =
                    std::fs::read(&staged_path).map_err(|_| DiscordError::SecretStorage)?;
                expected.as_slice() == <[u8; 32]>::from(Sha256::digest(&staged)).as_slice()
            }
            _ => false,
        };
        if promote {
            promote_secret(&staged_path, &self.secret_path(connection_id))
        } else {
            remove_secret_idempotently(&staged_path)
        }
    }

    async fn factory_id(&self) -> Result<uuid::Uuid, DiscordError> {
        self.repository
            .factory_id()
            .await
            .map(|id| id.into_uuid())
            .map_err(|_| DiscordError::FactoryScopeUnavailable)
    }

    fn secret_path(&self, connection_id: &str) -> PathBuf {
        self.secret_directory
            .join(format!("discord-{connection_id}-bot-token"))
    }

    fn staged_secret_path(&self, connection_id: &str) -> PathBuf {
        self.secret_directory
            .join(format!("discord-{connection_id}-bot-token.staged"))
    }
}

#[derive(Debug, Error)]
pub enum DiscordError {
    #[error("Discord credential is empty")]
    EmptyCredential,
    #[error("Discord connection identifier is invalid")]
    InvalidConnectionId,
    #[error("Discord destination identifier is invalid")]
    InvalidDestination,
    #[error("Discord destination allowlist is empty")]
    EmptyDestinationAllowlist,
    #[error("Discord credential was rejected")]
    CredentialRejected,
    #[error("Discord destination was rejected")]
    DestinationRejected,
    #[error("Discord connection is not configured")]
    NotConfigured,
    #[error("stored Discord credential is invalid")]
    InvalidStoredCredential,
    #[error("Discord message is invalid")]
    InvalidMessage,
    #[error("Discord request was rejected with status {0}")]
    RequestRejected(u16),
    #[error("Discord returned an invalid response")]
    InvalidResponse,
    #[error("Discord request failed")]
    Http,
    #[error("Discord secret storage failed")]
    SecretStorage,
    #[error("enabled default Factory scope is unavailable")]
    FactoryScopeUnavailable,
    #[error("Discord secret state is ambiguous")]
    AmbiguousSecretState,
    #[error("Discord persistence failed")]
    Database(#[from] sqlx::Error),
}

#[derive(Deserialize)]
struct CurrentUser {
    #[serde(default)]
    bot: bool,
}

#[derive(Deserialize)]
struct CurrentApplication {
    id: String,
    verify_key: String,
}

#[derive(Deserialize)]
struct DiscordChannel {
    id: String,
    #[serde(rename = "type")]
    kind: u8,
    guild_id: Option<String>,
    parent_id: Option<String>,
}

#[derive(Deserialize)]
struct CreatedMessage {
    id: String,
}

async fn decode_response<T: for<'de> Deserialize<'de>>(
    response: reqwest::Response,
) -> Result<T, DiscordError> {
    if response.status() == StatusCode::UNAUTHORIZED || response.status() == StatusCode::FORBIDDEN {
        return Err(DiscordError::CredentialRejected);
    }
    if !response.status().is_success() {
        return Err(DiscordError::RequestRejected(response.status().as_u16()));
    }
    response
        .json()
        .await
        .map_err(|_| DiscordError::InvalidResponse)
}

fn validate_connection_id(value: &str) -> Result<(), DiscordError> {
    let mut bytes = value.bytes();
    if !(1..=64).contains(&value.len())
        || !bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        || !bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(DiscordError::InvalidConnectionId);
    }
    Ok(())
}

fn snowflake(value: &str) -> Result<(), DiscordError> {
    if (1..=20).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit()) {
        Ok(())
    } else {
        Err(DiscordError::InvalidDestination)
    }
}

fn decode_public_key(value: &str) -> Result<[u8; 32], DiscordError> {
    if value.len() != 64 {
        return Err(DiscordError::InvalidResponse);
    }
    let mut key = [0_u8; 32];
    for (index, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)
            .map_err(|_| DiscordError::InvalidResponse)?;
    }
    Ok(key)
}

fn stable_nonce(idempotency_key: &str) -> String {
    let digest = Sha256::digest(idempotency_key.as_bytes());
    digest[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn remove_secret_idempotently(path: &Path) -> Result<(), DiscordError> {
    match std::fs::remove_file(path) {
        Ok(()) => sync_parent(path),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(DiscordError::SecretStorage),
    }
}

fn promote_secret(staged: &Path, canonical: &Path) -> Result<(), DiscordError> {
    std::fs::rename(staged, canonical).map_err(|_| DiscordError::SecretStorage)?;
    let parent = canonical.parent().ok_or(DiscordError::SecretStorage)?;
    std::fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| DiscordError::SecretStorage)
}

fn write_secret_atomically(path: &Path, value: &[u8]) -> Result<(), DiscordError> {
    let parent = path.parent().ok_or(DiscordError::SecretStorage)?;
    std::fs::create_dir_all(parent).map_err(|_| DiscordError::SecretStorage)?;
    let temporary = path.with_extension("tmp");
    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options
            .open(&temporary)
            .map_err(|_| DiscordError::SecretStorage)?;
        file.write_all(value)
            .and_then(|_| file.sync_all())
            .map_err(|_| DiscordError::SecretStorage)?;
        std::fs::rename(&temporary, path).map_err(|_| DiscordError::SecretStorage)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
                .map_err(|_| DiscordError::SecretStorage)?;
        }
        sync_parent(path)
    })();
    if result.is_err() && temporary.is_file() {
        std::fs::remove_file(&temporary).map_err(|_| DiscordError::SecretStorage)?;
        sync_parent(path)?;
    }
    result
}

fn sync_parent(path: &Path) -> Result<(), DiscordError> {
    let parent = path.parent().ok_or(DiscordError::SecretStorage)?;
    std::fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| DiscordError::SecretStorage)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use axum::{
        Json, Router,
        extract::{Path, State},
        http::HeaderMap,
        routing::{get, post},
    };
    use serde_json::{Value, json};
    use sqlx::PgPool;

    use super::*;

    #[derive(Clone)]
    struct MockControl {
        destinations: Arc<Mutex<Vec<MessageDestination>>>,
    }

    impl DiscordControlPort for MockControl {
        async fn verify_credential(
            &self,
            credential: &DiscordCredential,
        ) -> Result<VerifiedDiscordApplication, DiscordError> {
            if credential.expose().starts_with("valid-") {
                Ok(VerifiedDiscordApplication {
                    application_id: "123456789".into(),
                    public_key: [7; 32],
                })
            } else {
                Err(DiscordError::CredentialRejected)
            }
        }

        async fn verify_destination(
            &self,
            _: &DiscordCredential,
            destination: &MessageDestination,
        ) -> Result<(), DiscordError> {
            self.destinations.lock().unwrap().push(destination.clone());
            Ok(())
        }
    }

    fn destination(thread: Option<&str>) -> MessageDestination {
        MessageDestination {
            guild_id: "111".into(),
            channel_id: "222".into(),
            thread_id: thread.map(str::to_owned),
        }
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn configures_rotates_and_disconnects_without_persisting_token(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let service = DiscordConnectionService::new(
            pool.clone(),
            MockControl {
                destinations: calls.clone(),
            },
            directory.path().join("secrets"),
        );
        let first = "valid-first-runtime-token".to_owned();
        let rotated = "valid-rotated-runtime-token".to_owned();
        let scopes = vec![destination(None), destination(Some("333"))];

        let settings = service
            .configure(
                "production",
                ConfigureDiscordConnection {
                    bot_token: first.clone(),
                    destinations: scopes.clone(),
                },
            )
            .await
            .unwrap();
        assert_eq!(settings.status, ConnectionStatus::Ready);
        assert_eq!(settings.application_id.as_deref(), Some("123456789"));
        assert_eq!(settings.destinations, scopes);
        assert_eq!(calls.lock().unwrap().len(), 2);
        assert!(
            service
                .destination_allowed("production", &destination(None))
                .await
                .unwrap()
        );
        assert!(
            !service
                .destination_allowed(
                    "production",
                    &MessageDestination {
                        guild_id: "111".into(),
                        channel_id: "999".into(),
                        thread_id: None,
                    },
                )
                .await
                .unwrap()
        );

        let secret_path = directory
            .path()
            .join("secrets/discord-production-bot-token");
        assert_eq!(std::fs::read_to_string(&secret_path).unwrap(), first);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&secret_path)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        let persisted: String = sqlx::query_scalar(
            "SELECT row_to_json(discord_connections)::text
             FROM discord_connections WHERE id = 'production'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!persisted.contains(&first));

        service
            .configure(
                "production",
                ConfigureDiscordConnection {
                    bot_token: rotated.clone(),
                    destinations: vec![destination(Some("333"))],
                },
            )
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&secret_path).unwrap(), rotated);
        assert!(
            !service
                .destination_allowed("production", &destination(None))
                .await
                .unwrap()
        );
        std::fs::write(&secret_path, "tampered").unwrap();
        assert_eq!(
            service.settings("production").await.unwrap().status,
            ConnectionStatus::Invalid
        );

        service.disconnect("production").await.unwrap();
        assert!(!secret_path.exists());
        assert_eq!(
            service.settings("production").await.unwrap().status,
            ConnectionStatus::NotConfigured
        );
    }

    #[derive(Clone)]
    struct HttpState {
        seen: Arc<Mutex<Vec<Value>>>,
    }

    async fn current_user(headers: HeaderMap) -> Json<Value> {
        assert_eq!(headers["authorization"], "Bot valid-http-token");
        Json(json!({"id":"999","bot":true}))
    }

    async fn application() -> Json<Value> {
        Json(json!({"id":"123456789","verify_key":"07".repeat(32)}))
    }

    async fn channel(Path(id): Path<String>) -> Json<Value> {
        match id.as_str() {
            "222" => Json(json!({"id":"222","type":0,"guild_id":"111","parent_id":null})),
            "333" => Json(json!({"id":"333","type":11,"guild_id":"111","parent_id":"222"})),
            _ => Json(json!({"id":id,"type":0,"guild_id":"999","parent_id":null})),
        }
    }

    async fn create_message(
        State(state): State<HttpState>,
        Path(channel): Path<String>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        assert_eq!(channel, "333");
        assert_eq!(headers["authorization"], "Bot valid-http-token");
        assert_eq!(body["content"], "deployment complete");
        assert_eq!(body["enforce_nonce"], true);
        assert_eq!(body["allowed_mentions"]["parse"], json!([]));
        assert_eq!(body["nonce"].as_str().unwrap().len(), 24);
        state.seen.lock().unwrap().push(body);
        Json(json!({"id":"444"}))
    }

    #[tokio::test]
    async fn http_adapter_verifies_scope_and_returns_typed_receipt() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let app = Router::new()
            .route("/users/@me", get(current_user))
            .route("/oauth2/applications/@me", get(application))
            .route("/channels/{id}", get(channel))
            .route("/channels/{id}/messages", post(create_message))
            .with_state(HttpState { seen: seen.clone() });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let api = HttpDiscordApi::with_base_url(format!("http://{address}")).unwrap();
        let credential = DiscordCredential::new("valid-http-token".into()).unwrap();
        let scope = destination(Some("333"));

        let verified = api.verify_credential(&credential).await.unwrap();
        assert_eq!(verified.application_id, "123456789");
        api.verify_destination(&credential, &scope).await.unwrap();
        let receipt = api
            .send_message(
                &credential,
                &SendMessageRequest {
                    destination: scope,
                    content: "deployment complete".into(),
                    reply_to_message_id: None,
                    idempotency_key: "run/node/1".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            receipt,
            MessageReceipt {
                provider: "discord",
                provider_message_id: "444".into(),
            }
        );
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn rotation_waits_for_the_shared_session_lock(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let service = DiscordConnectionService::new(
            pool.clone(),
            MockControl {
                destinations: Arc::new(Mutex::new(Vec::new())),
            },
            directory.path().join("secrets"),
        );
        service
            .configure(
                "production",
                ConfigureDiscordConnection {
                    bot_token: "valid-before-lock".into(),
                    destinations: vec![destination(None)],
                },
            )
            .await
            .unwrap();
        let factory_id: uuid::Uuid = sqlx::query_scalar("SELECT autofactum_default_factory_id()")
            .fetch_one(&pool)
            .await
            .unwrap();
        let mut blocker = pool.acquire().await.unwrap();
        sqlx::query("SELECT pg_advisory_lock(hashtextextended($1::text || ':' || $2, 0))")
            .bind(factory_id)
            .bind("production")
            .execute(&mut *blocker)
            .await
            .unwrap();

        let rotating = service.clone();
        let mut task = tokio::spawn(async move {
            rotating
                .configure(
                    "production",
                    ConfigureDiscordConnection {
                        bot_token: "valid-after-lock".into(),
                        destinations: vec![destination(Some("333"))],
                    },
                )
                .await
        });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut task)
                .await
                .is_err()
        );
        let secret_path = directory
            .path()
            .join("secrets/discord-production-bot-token");
        assert_eq!(
            std::fs::read_to_string(&secret_path).unwrap(),
            "valid-before-lock"
        );

        drop(blocker);
        task.await.unwrap().unwrap();
        assert_eq!(
            std::fs::read_to_string(secret_path).unwrap(),
            "valid-after-lock"
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn cancelled_lock_holder_closes_the_locked_session(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let service = DiscordConnectionService::new(
            pool.clone(),
            MockControl {
                destinations: Arc::new(Mutex::new(Vec::new())),
            },
            directory.path().join("secrets"),
        );
        let factory_id: uuid::Uuid = sqlx::query_scalar("SELECT autofactum_default_factory_id()")
            .fetch_one(&pool)
            .await
            .unwrap();
        let (locked, observed) = tokio::sync::oneshot::channel();
        let holder = tokio::spawn(async move {
            let _database = service
                .lock_connection(factory_id, "cancelled")
                .await
                .unwrap();
            locked.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        observed.await.unwrap();
        holder.abort();
        assert!(holder.await.unwrap_err().is_cancelled());

        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let mut verifier = pool.acquire().await.unwrap();
                let acquired: bool = sqlx::query_scalar(
                    "SELECT pg_try_advisory_lock(hashtextextended($1::text || ':' || $2, 0))",
                )
                .bind(factory_id)
                .bind("cancelled")
                .fetch_one(&mut *verifier)
                .await
                .unwrap();
                if acquired {
                    sqlx::query(
                        "SELECT pg_advisory_unlock(hashtextextended($1::text || ':' || $2, 0))",
                    )
                    .bind(factory_id)
                    .bind("cancelled")
                    .execute(&mut *verifier)
                    .await
                    .unwrap();
                    break;
                }
                drop(verifier);
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn staging_failure_removes_temporary_secret_and_retry_succeeds(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let service = DiscordConnectionService::new(
            pool,
            MockControl {
                destinations: Arc::new(Mutex::new(Vec::new())),
            },
            directory.path().join("secrets"),
        );
        service
            .configure(
                "production",
                ConfigureDiscordConnection {
                    bot_token: "valid-before-stage-failure".into(),
                    destinations: vec![destination(None)],
                },
            )
            .await
            .unwrap();
        let canonical = service.secret_path("production");
        let staged = service.staged_secret_path("production");
        let temporary = staged.with_extension("tmp");
        std::fs::create_dir(&staged).unwrap();

        assert!(matches!(
            service
                .configure(
                    "production",
                    ConfigureDiscordConnection {
                        bot_token: "valid-stage-failure".into(),
                        destinations: vec![destination(Some("333"))],
                    },
                )
                .await,
            Err(DiscordError::SecretStorage)
        ));
        assert!(!temporary.exists());
        assert_eq!(
            std::fs::read_to_string(&canonical).unwrap(),
            "valid-before-stage-failure"
        );

        std::fs::remove_dir(&staged).unwrap();
        service
            .configure(
                "production",
                ConfigureDiscordConnection {
                    bot_token: "valid-stage-retry".into(),
                    destinations: vec![destination(Some("333"))],
                },
            )
            .await
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(canonical).unwrap(),
            "valid-stage-retry"
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn promotion_failure_keeps_committed_stage_for_recovery(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let service = DiscordConnectionService::new(
            pool,
            MockControl {
                destinations: Arc::new(Mutex::new(Vec::new())),
            },
            directory.path().join("secrets"),
        );
        service
            .configure(
                "production",
                ConfigureDiscordConnection {
                    bot_token: "valid-before-promotion-failure".into(),
                    destinations: vec![destination(None)],
                },
            )
            .await
            .unwrap();
        let canonical = service.secret_path("production");
        let staged = service.staged_secret_path("production");
        std::fs::remove_file(&canonical).unwrap();
        std::fs::create_dir(&canonical).unwrap();

        assert!(matches!(
            service
                .configure(
                    "production",
                    ConfigureDiscordConnection {
                        bot_token: "valid-committed-stage".into(),
                        destinations: vec![destination(Some("333"))],
                    },
                )
                .await,
            Err(DiscordError::SecretStorage)
        ));
        assert_eq!(
            std::fs::read_to_string(&staged).unwrap(),
            "valid-committed-stage"
        );

        std::fs::remove_dir(&canonical).unwrap();
        service.reconcile_disconnected_secrets().await.unwrap();
        assert!(!staged.exists());
        assert_eq!(
            std::fs::read_to_string(canonical).unwrap(),
            "valid-committed-stage"
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn startup_removes_abandoned_first_setup_stage_and_temporary_file(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let service = DiscordConnectionService::new(
            pool,
            MockControl {
                destinations: Arc::new(Mutex::new(Vec::new())),
            },
            directory.path().join("secrets"),
        );
        let staged = service.staged_secret_path("abandoned");
        let temporary = staged.with_extension("tmp");
        write_secret_atomically(&staged, b"valid-abandoned-stage").unwrap();
        std::fs::write(&temporary, b"partial-secret").unwrap();

        service.reconcile_disconnected_secrets().await.unwrap();
        assert!(!staged.exists());
        assert!(!temporary.exists());
        service.reconcile_disconnected_secrets().await.unwrap();
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn disconnect_removes_canonical_staged_and_temporary_secrets(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let service = DiscordConnectionService::new(
            pool,
            MockControl {
                destinations: Arc::new(Mutex::new(Vec::new())),
            },
            directory.path().join("secrets"),
        );
        service
            .configure(
                "production",
                ConfigureDiscordConnection {
                    bot_token: "valid-before-disconnect".into(),
                    destinations: vec![destination(None)],
                },
            )
            .await
            .unwrap();
        let canonical = service.secret_path("production");
        let staged = service.staged_secret_path("production");
        let temporary = staged.with_extension("tmp");
        std::fs::write(&staged, b"staged-secret").unwrap();
        std::fs::write(&temporary, b"partial-secret").unwrap();

        service.disconnect("production").await.unwrap();
        assert!(!canonical.exists());
        assert!(!staged.exists());
        assert!(!temporary.exists());
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn startup_cleanup_preserves_precommit_state_and_removes_postcommit_secret(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let service = DiscordConnectionService::new(
            pool.clone(),
            MockControl {
                destinations: Arc::new(Mutex::new(Vec::new())),
            },
            directory.path().join("secrets"),
        );
        service
            .configure(
                "production",
                ConfigureDiscordConnection {
                    bot_token: "valid-before-crash".into(),
                    destinations: vec![destination(None)],
                },
            )
            .await
            .unwrap();
        let factory_id: uuid::Uuid = sqlx::query_scalar("SELECT autofactum_default_factory_id()")
            .fetch_one(&pool)
            .await
            .unwrap();
        let secret_path = directory
            .path()
            .join("secrets/discord-production-bot-token");

        // A process stop before commit leaves both the database and canonical
        // secret in the ready state.
        let mut transaction = pool.begin().await.unwrap();
        sqlx::query("DELETE FROM discord_connections WHERE factory_id = $1 AND id = $2")
            .bind(factory_id)
            .bind("production")
            .execute(&mut *transaction)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE discord_connection_lifecycle SET status = 'disconnected'
             WHERE factory_id = $1 AND connection_id = $2",
        )
        .bind(factory_id)
        .bind("production")
        .execute(&mut *transaction)
        .await
        .unwrap();
        transaction.rollback().await.unwrap();
        service.reconcile_disconnected_secrets().await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&secret_path).unwrap(),
            "valid-before-crash"
        );
        assert_eq!(
            service.settings("production").await.unwrap().status,
            ConnectionStatus::Ready
        );

        // A process stop after commit leaves an unusable file which startup
        // cleanup removes idempotently.
        let mut transaction = pool.begin().await.unwrap();
        sqlx::query(
            "DELETE FROM discord_connection_destinations
             WHERE factory_id = $1 AND connection_id = $2",
        )
        .bind(factory_id)
        .bind("production")
        .execute(&mut *transaction)
        .await
        .unwrap();
        sqlx::query("DELETE FROM discord_connections WHERE factory_id = $1 AND id = $2")
            .bind(factory_id)
            .bind("production")
            .execute(&mut *transaction)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE discord_connection_lifecycle SET status = 'disconnected'
             WHERE factory_id = $1 AND connection_id = $2",
        )
        .bind(factory_id)
        .bind("production")
        .execute(&mut *transaction)
        .await
        .unwrap();
        transaction.commit().await.unwrap();
        assert!(secret_path.exists());
        assert_eq!(
            service.settings("production").await.unwrap().status,
            ConnectionStatus::NotConfigured
        );
        service.reconcile_disconnected_secrets().await.unwrap();
        service.reconcile_disconnected_secrets().await.unwrap();
        assert!(!secret_path.exists());
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn startup_cleanup_recovers_only_committed_staged_rotation(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let service = DiscordConnectionService::new(
            pool.clone(),
            MockControl {
                destinations: Arc::new(Mutex::new(Vec::new())),
            },
            directory.path().join("secrets"),
        );
        service
            .configure(
                "production",
                ConfigureDiscordConnection {
                    bot_token: "valid-before-stage".into(),
                    destinations: vec![destination(None)],
                },
            )
            .await
            .unwrap();
        let canonical = service.secret_path("production");
        let staged = service.staged_secret_path("production");

        write_secret_atomically(&staged, b"valid-committed-stage").unwrap();
        let committed_fingerprint: [u8; 32] = Sha256::digest(b"valid-committed-stage").into();
        sqlx::query(
            "UPDATE discord_connections SET bot_token_sha256 = $1
             WHERE factory_id = autofactum_default_factory_id() AND id = 'production'",
        )
        .bind(committed_fingerprint.as_slice())
        .execute(&pool)
        .await
        .unwrap();
        service.reconcile_disconnected_secrets().await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&canonical).unwrap(),
            "valid-committed-stage"
        );
        assert!(!staged.exists());
        assert_eq!(
            service.settings("production").await.unwrap().status,
            ConnectionStatus::Ready
        );

        write_secret_atomically(&staged, b"valid-uncommitted-stage").unwrap();
        service.reconcile_disconnected_secrets().await.unwrap();
        assert!(!staged.exists());
        assert_eq!(
            std::fs::read_to_string(&canonical).unwrap(),
            "valid-committed-stage"
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn startup_cleanup_fails_closed_on_ambiguous_secret(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let secret_directory = directory.path().join("secrets");
        std::fs::create_dir_all(&secret_directory).unwrap();
        let secret_path = secret_directory.join("discord-orphan-bot-token");
        std::fs::write(&secret_path, "must-not-delete").unwrap();
        let service = DiscordConnectionService::new(
            pool,
            MockControl {
                destinations: Arc::new(Mutex::new(Vec::new())),
            },
            secret_directory,
        );

        assert!(matches!(
            service.reconcile_disconnected_secrets().await,
            Err(DiscordError::AmbiguousSecretState)
        ));
        assert_eq!(
            std::fs::read_to_string(secret_path).unwrap(),
            "must-not-delete"
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn reconnect_waits_behind_startup_cleanup_and_new_secret_survives(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let service = DiscordConnectionService::new(
            pool.clone(),
            MockControl {
                destinations: Arc::new(Mutex::new(Vec::new())),
            },
            directory.path().join("secrets"),
        );
        service
            .configure(
                "production",
                ConfigureDiscordConnection {
                    bot_token: "valid-old-secret".into(),
                    destinations: vec![destination(None)],
                },
            )
            .await
            .unwrap();
        let factory_id: uuid::Uuid = sqlx::query_scalar("SELECT autofactum_default_factory_id()")
            .fetch_one(&pool)
            .await
            .unwrap();
        let mut transaction = pool.begin().await.unwrap();
        sqlx::query(
            "DELETE FROM discord_connection_destinations
             WHERE factory_id = $1 AND connection_id = $2",
        )
        .bind(factory_id)
        .bind("production")
        .execute(&mut *transaction)
        .await
        .unwrap();
        sqlx::query("DELETE FROM discord_connections WHERE factory_id = $1 AND id = $2")
            .bind(factory_id)
            .bind("production")
            .execute(&mut *transaction)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE discord_connection_lifecycle SET status = 'disconnected'
             WHERE factory_id = $1 AND connection_id = $2",
        )
        .bind(factory_id)
        .bind("production")
        .execute(&mut *transaction)
        .await
        .unwrap();
        transaction.commit().await.unwrap();

        let mut blocker = pool.acquire().await.unwrap();
        sqlx::query("SELECT pg_advisory_lock(hashtextextended($1::text || ':' || $2, 0))")
            .bind(factory_id)
            .bind("production")
            .execute(&mut *blocker)
            .await
            .unwrap();
        let cleaning_service = service.clone();
        let cleaning =
            tokio::spawn(async move { cleaning_service.reconcile_disconnected_secrets().await });
        wait_for_advisory_waiters(&pool, 1).await;

        let reconnecting_service = service.clone();
        let reconnecting = tokio::spawn(async move {
            reconnecting_service
                .configure(
                    "production",
                    ConfigureDiscordConnection {
                        bot_token: "valid-new-secret".into(),
                        destinations: vec![destination(Some("333"))],
                    },
                )
                .await
        });
        wait_for_advisory_waiters(&pool, 2).await;
        drop(blocker);

        cleaning.await.unwrap().unwrap();
        reconnecting.await.unwrap().unwrap();
        assert_eq!(
            std::fs::read_to_string(
                directory
                    .path()
                    .join("secrets/discord-production-bot-token")
            )
            .unwrap(),
            "valid-new-secret"
        );
        assert_eq!(
            service.settings("production").await.unwrap().status,
            ConnectionStatus::Ready
        );
    }

    async fn wait_for_advisory_waiters(pool: &PgPool, expected: i64) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                let waiting: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM pg_locks
                     WHERE locktype = 'advisory' AND NOT granted",
                )
                .fetch_one(pool)
                .await
                .unwrap();
                if waiting >= expected {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }

    #[test]
    fn credentials_are_redacted_and_connection_ids_cannot_escape_secret_directory() {
        let credential = DiscordCredential::new("do-not-print".into()).unwrap();
        assert_eq!(format!("{credential:?}"), "DiscordCredential([REDACTED])");
        assert!(validate_connection_id("../escape").is_err());
        assert!(validate_connection_id("/absolute").is_err());
        assert!(validate_connection_id("production-discord").is_ok());
    }
}

mod trusted_reactions;

pub use trusted_reactions::{
    DiscordHumanIdentity, DiscordIdentityLink, DiscordReactionPort, DiscordReactionService,
    DiscordReactionUser, DiscordReactionWatch, ReactionPollOutcome, RecentDiscordInteraction,
    TrustError, VerifiedDiscordHuman,
};
