use std::path::PathBuf;

use autofactum_storage::PgRunRepository;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use thiserror::Error;
use uuid::Uuid;

use super::{
    DiscordConnectionService, DiscordControlPort, DiscordCredential, HttpDiscordApi,
    MessageDestination,
};

const APPROVE: &str = "✅";
const REJECT: &str = "❌";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedDiscordHuman {
    pub user_id: String,
    pub provenance: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordReactionUser {
    pub user_id: String,
    pub bot: bool,
    pub system: bool,
}

#[allow(async_fn_in_trait)]
pub trait DiscordReactionPort: Send + Sync {
    async fn verify_human(
        &self,
        credential: &DiscordCredential,
        guild_id: &str,
        user_id: &str,
    ) -> Result<VerifiedDiscordHuman, TrustError>;

    async fn verify_message(
        &self,
        credential: &DiscordCredential,
        target_id: &str,
        message_id: &str,
    ) -> Result<(), TrustError>;

    async fn seed_decision_reactions(
        &self,
        credential: &DiscordCredential,
        target_id: &str,
        message_id: &str,
    ) -> Result<(), TrustError>;

    async fn reaction_users(
        &self,
        credential: &DiscordCredential,
        target_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<Vec<DiscordReactionUser>, TrustError>;
}

#[derive(Deserialize)]
struct ProviderUser {
    id: String,
    #[serde(default)]
    bot: bool,
    #[serde(default)]
    system: bool,
}

#[derive(Deserialize)]
struct ProviderMember {
    user: ProviderUser,
}

#[derive(Deserialize)]
struct ProviderMessage {
    id: String,
    channel_id: String,
    webhook_id: Option<String>,
}

impl HttpDiscordApi {
    async fn trust_get<T: for<'de> Deserialize<'de>>(
        &self,
        credential: &DiscordCredential,
        path: &str,
    ) -> Result<T, TrustError> {
        let response = self
            .client
            .get(format!("{}{path}", self.base_url.trim_end_matches('/')))
            .header("authorization", format!("Bot {}", credential.expose()))
            .send()
            .await
            .map_err(|_| TrustError::ProviderUnavailable)?;
        decode(response).await
    }

    async fn put_empty(
        &self,
        credential: &DiscordCredential,
        path: &str,
    ) -> Result<(), TrustError> {
        let response = self
            .client
            .put(format!("{}{path}", self.base_url.trim_end_matches('/')))
            .header("authorization", format!("Bot {}", credential.expose()))
            .send()
            .await
            .map_err(|_| TrustError::ProviderUnavailable)?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(status_error(response.status()))
        }
    }
}

impl DiscordReactionPort for HttpDiscordApi {
    async fn verify_human(
        &self,
        credential: &DiscordCredential,
        guild_id: &str,
        user_id: &str,
    ) -> Result<VerifiedDiscordHuman, TrustError> {
        snowflake(guild_id)?;
        snowflake(user_id)?;
        let member: ProviderMember = self
            .trust_get(credential, &format!("/guilds/{guild_id}/members/{user_id}"))
            .await?;
        if member.user.id != user_id {
            return Err(TrustError::ProviderIdentityMismatch);
        }
        if member.user.bot || member.user.system {
            return Err(TrustError::AutomationIdentity);
        }
        Ok(VerifiedDiscordHuman {
            user_id: member.user.id,
            provenance: "discord.guild-member.v10",
        })
    }

    async fn verify_message(
        &self,
        credential: &DiscordCredential,
        target_id: &str,
        message_id: &str,
    ) -> Result<(), TrustError> {
        snowflake(target_id)?;
        snowflake(message_id)?;
        let message: ProviderMessage = self
            .trust_get(
                credential,
                &format!("/channels/{target_id}/messages/{message_id}"),
            )
            .await?;
        if message.id != message_id
            || message.channel_id != target_id
            || message.webhook_id.is_some()
        {
            return Err(TrustError::MessageRejected);
        }
        Ok(())
    }

    async fn seed_decision_reactions(
        &self,
        credential: &DiscordCredential,
        target_id: &str,
        message_id: &str,
    ) -> Result<(), TrustError> {
        self.verify_message(credential, target_id, message_id)
            .await?;
        for encoded in ["%E2%9C%85", "%E2%9D%8C"] {
            self.put_empty(
                credential,
                &format!("/channels/{target_id}/messages/{message_id}/reactions/{encoded}/@me"),
            )
            .await?;
        }
        Ok(())
    }

    async fn reaction_users(
        &self,
        credential: &DiscordCredential,
        target_id: &str,
        message_id: &str,
        emoji: &str,
    ) -> Result<Vec<DiscordReactionUser>, TrustError> {
        snowflake(target_id)?;
        snowflake(message_id)?;
        let encoded = match emoji {
            APPROVE => "%E2%9C%85",
            REJECT => "%E2%9D%8C",
            _ => return Err(TrustError::InvalidInput),
        };
        let mut after: Option<String> = None;
        let mut users = Vec::new();
        loop {
            let suffix = after
                .as_deref()
                .map_or(String::new(), |value| format!("&after={value}"));
            let page: Vec<ProviderUser> = self
                .trust_get(
                    credential,
                    &format!(
                        "/channels/{target_id}/messages/{message_id}/reactions/{encoded}?limit=100{suffix}"
                    ),
                )
                .await?;
            let count = page.len();
            for user in page {
                snowflake(&user.id)?;
                after = Some(user.id.clone());
                users.push(DiscordReactionUser {
                    user_id: user.id,
                    bot: user.bot,
                    system: user.system,
                });
            }
            if count < 100 {
                break;
            }
        }
        Ok(users)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscordHumanIdentity {
    pub id: Uuid,
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscordIdentityLink {
    pub human_identity_id: Uuid,
    pub user_id: String,
    pub connection_id: Option<String>,
    pub guild_id: Option<String>,
    pub lifecycle_state: String,
    pub verification_provenance: Option<String>,
    pub verified_at: Option<String>,
    pub revoked_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscordReactionWatch {
    pub id: Uuid,
    pub connection_id: String,
    pub destination: MessageDestination,
    pub provider_message_id: String,
    pub status: String,
    pub last_outcome: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RecentDiscordInteraction {
    pub connection_id: String,
    pub provider_message_id: String,
    pub emoji: String,
    pub provider_subject: String,
    pub trusted: bool,
    pub outcome: String,
    pub human_identity_id: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReactionPollOutcome {
    Idle,
    Advanced,
}

#[derive(Clone)]
pub struct DiscordReactionService<A> {
    pool: PgPool,
    repository: PgRunRepository,
    api: A,
    connections: DiscordConnectionService<A>,
}

impl<A> DiscordReactionService<A>
where
    A: Clone + DiscordControlPort + DiscordReactionPort,
{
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
            pool: pool.clone(),
            repository: repository.clone(),
            connections: DiscordConnectionService::new_with_repository(
                pool,
                api.clone(),
                secret_directory,
                repository,
            ),
            api,
        }
    }

    async fn factory_id(&self) -> Result<Uuid, TrustError> {
        self.repository
            .factory_id()
            .await
            .map(|id| id.into_uuid())
            .map_err(|_| TrustError::FactoryScopeUnavailable)
    }

    pub async fn create_human(&self, display_name: &str) -> Result<Uuid, TrustError> {
        let display_name = display_name.trim();
        if display_name.is_empty() {
            return Err(TrustError::InvalidInput);
        }
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO human_identities (id, display_name) VALUES ($1, $2)")
            .bind(id)
            .bind(display_name)
            .execute(&self.pool)
            .await?;
        Ok(id)
    }

    pub async fn list_humans(&self) -> Result<Vec<DiscordHumanIdentity>, TrustError> {
        let rows =
            sqlx::query("SELECT id, display_name FROM human_identities ORDER BY display_name, id")
                .fetch_all(&self.pool)
                .await?;
        rows.into_iter()
            .map(|row| {
                Ok(DiscordHumanIdentity {
                    id: row.try_get("id")?,
                    display_name: row.try_get("display_name")?,
                })
            })
            .collect()
    }

    pub async fn list_links(&self) -> Result<Vec<DiscordIdentityLink>, TrustError> {
        let factory_id = self.factory_id().await?;
        let rows = sqlx::query(
            "SELECT human_identity_id, provider_subject, connection_id, guild_id,
                    lifecycle_state, verification_provenance,
                    verified_at::text AS verified_at, revoked_at::text AS revoked_at
             FROM provider_identity_links WHERE factory_id = $1 AND provider = 'discord'
             ORDER BY human_identity_id, provider_subject",
        )
        .bind(factory_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(DiscordIdentityLink {
                    human_identity_id: row.try_get("human_identity_id")?,
                    user_id: row.try_get("provider_subject")?,
                    connection_id: row.try_get("connection_id")?,
                    guild_id: row.try_get("guild_id")?,
                    lifecycle_state: row.try_get("lifecycle_state")?,
                    verification_provenance: row.try_get("verification_provenance")?,
                    verified_at: row.try_get("verified_at")?,
                    revoked_at: row.try_get("revoked_at")?,
                })
            })
            .collect()
    }

    pub async fn list_watches(&self) -> Result<Vec<DiscordReactionWatch>, TrustError> {
        let factory_id = self.factory_id().await?;
        let rows = sqlx::query(
            "SELECT id, connection_id, guild_id, channel_id, thread_id,
                    provider_message_id, status, last_outcome
             FROM discord_reaction_watches WHERE factory_id = $1 ORDER BY created_at, id",
        )
        .bind(factory_id)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                let thread_id: String = row.try_get("thread_id")?;
                Ok(DiscordReactionWatch {
                    id: row.try_get("id")?,
                    connection_id: row.try_get("connection_id")?,
                    destination: MessageDestination {
                        guild_id: row.try_get("guild_id")?,
                        channel_id: row.try_get("channel_id")?,
                        thread_id: (!thread_id.is_empty()).then_some(thread_id),
                    },
                    provider_message_id: row.try_get("provider_message_id")?,
                    status: row.try_get("status")?,
                    last_outcome: row.try_get("last_outcome")?,
                })
            })
            .collect()
    }

    pub async fn recent_interactions(
        &self,
        limit: i64,
    ) -> Result<Vec<RecentDiscordInteraction>, TrustError> {
        if !(1..=100).contains(&limit) {
            return Err(TrustError::InvalidInput);
        }
        let factory_id = self.factory_id().await?;
        let rows = sqlx::query(
            "SELECT connection_id, provider_message_id, emoji, provider_subject,
                    trusted, outcome, human_identity_id
             FROM provider_interactions
             WHERE factory_id = $1 AND provider = 'discord' AND kind = 'reaction'
             ORDER BY received_at DESC, id DESC LIMIT $2",
        )
        .bind(factory_id)
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                Ok(RecentDiscordInteraction {
                    connection_id: row.try_get("connection_id")?,
                    provider_message_id: row.try_get("provider_message_id")?,
                    emoji: row.try_get("emoji")?,
                    provider_subject: row.try_get("provider_subject")?,
                    trusted: row.try_get("trusted")?,
                    outcome: row.try_get("outcome")?,
                    human_identity_id: row.try_get("human_identity_id")?,
                })
            })
            .collect()
    }

    pub async fn link(
        &self,
        human_identity_id: Uuid,
        connection_id: &str,
        guild_id: &str,
        user_id: &str,
    ) -> Result<(), TrustError> {
        self.verify_and_store(human_identity_id, connection_id, guild_id, user_id, true)
            .await
    }

    pub async fn reverify(
        &self,
        human_identity_id: Uuid,
        connection_id: &str,
        guild_id: &str,
        user_id: &str,
    ) -> Result<(), TrustError> {
        self.verify_and_store(human_identity_id, connection_id, guild_id, user_id, false)
            .await
    }

    async fn verify_and_store(
        &self,
        human_identity_id: Uuid,
        connection_id: &str,
        guild_id: &str,
        user_id: &str,
        require_unlinked: bool,
    ) -> Result<(), TrustError> {
        snowflake(guild_id)?;
        snowflake(user_id)?;
        let factory_id = self.factory_id().await?;
        let guild_allowed: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM discord_connection_destinations
             WHERE factory_id = $1 AND connection_id = $2 AND guild_id = $3)",
        )
        .bind(factory_id)
        .bind(connection_id)
        .bind(guild_id)
        .fetch_one(&self.pool)
        .await?;
        if !guild_allowed {
            return Err(TrustError::DestinationNotAllowed);
        }
        let credential = self.connections.credential(connection_id).await?;
        let verified = self
            .api
            .verify_human(&credential, guild_id, user_id)
            .await?;
        let mut transaction = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO provider_identity_verifications
             (id, provider, provider_subject, human_identity_id, connection_id,
              guild_id, provenance, account_kind, outcome, factory_id)
             VALUES ($1, 'discord', $2, $3, $4, $5, $6, 'human', 'verified', $7)",
        )
        .bind(Uuid::now_v7())
        .bind(&verified.user_id)
        .bind(human_identity_id)
        .bind(connection_id)
        .bind(guild_id)
        .bind(verified.provenance)
        .bind(factory_id)
        .execute(&mut *transaction)
        .await?;
        let updated = sqlx::query(
            "INSERT INTO provider_identity_links
             (provider, provider_subject, human_identity_id, connection_id, guild_id,
              lifecycle_state, verification_provenance, verified_at, revoked_at, factory_id)
             VALUES ('discord', $1, $2, $3, $4, 'active', $5, now(), NULL, $6)
             ON CONFLICT (factory_id, provider, provider_subject) DO UPDATE SET
               connection_id = EXCLUDED.connection_id,
               guild_id = EXCLUDED.guild_id,
               lifecycle_state = 'active',
               verification_provenance = EXCLUDED.verification_provenance,
               verified_at = now(), revoked_at = NULL, updated_at = now()
             WHERE provider_identity_links.human_identity_id = EXCLUDED.human_identity_id
               AND ($7 = false OR provider_identity_links.lifecycle_state <> 'active')
             RETURNING provider_subject",
        )
        .bind(&verified.user_id)
        .bind(human_identity_id)
        .bind(connection_id)
        .bind(guild_id)
        .bind(verified.provenance)
        .bind(factory_id)
        .bind(require_unlinked)
        .fetch_optional(&mut *transaction)
        .await?;
        if updated.is_none() {
            return Err(TrustError::IdentityConflict);
        }
        transaction.commit().await?;
        Ok(())
    }

    pub async fn revoke(&self, human_identity_id: Uuid, user_id: &str) -> Result<(), TrustError> {
        let factory_id = self.factory_id().await?;
        let changed = sqlx::query(
            "UPDATE provider_identity_links
             SET lifecycle_state = 'revoked', revoked_at = now(), updated_at = now()
             WHERE factory_id = $1 AND provider = 'discord' AND provider_subject = $2
               AND human_identity_id = $3 AND lifecycle_state = 'active'",
        )
        .bind(factory_id)
        .bind(user_id)
        .bind(human_identity_id)
        .execute(&self.pool)
        .await?;
        if changed.rows_affected() != 1 {
            return Err(TrustError::IdentityNotFound);
        }
        Ok(())
    }

    pub async fn create_watch(
        &self,
        connection_id: &str,
        destination: MessageDestination,
        message_id: &str,
    ) -> Result<Uuid, TrustError> {
        snowflake(message_id)?;
        if !self
            .connections
            .destination_allowed(connection_id, &destination)
            .await?
        {
            return Err(TrustError::DestinationNotAllowed);
        }
        let credential = self.connections.credential(connection_id).await?;
        let target = destination
            .thread_id
            .as_deref()
            .unwrap_or(&destination.channel_id);
        self.api
            .seed_decision_reactions(&credential, target, message_id)
            .await?;
        let proposed_id = Uuid::now_v7();
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "INSERT INTO discord_reaction_watches
             (id, connection_id, guild_id, channel_id, thread_id, provider_message_id, factory_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (factory_id, connection_id, provider_message_id) DO UPDATE
             SET updated_at = discord_reaction_watches.updated_at
             RETURNING id, guild_id, channel_id, thread_id",
        )
        .bind(proposed_id)
        .bind(connection_id)
        .bind(&destination.guild_id)
        .bind(&destination.channel_id)
        .bind(destination.thread_id.as_deref().unwrap_or(""))
        .bind(message_id)
        .bind(factory_id)
        .fetch_one(&self.pool)
        .await?;
        let persisted_guild: String = row.try_get("guild_id")?;
        let persisted_channel: String = row.try_get("channel_id")?;
        let persisted_thread: String = row.try_get("thread_id")?;
        if persisted_guild != destination.guild_id
            || persisted_channel != destination.channel_id
            || persisted_thread != destination.thread_id.as_deref().unwrap_or("")
        {
            return Err(TrustError::WatchConflict);
        }
        Ok(row.try_get("id")?)
    }

    pub async fn poll_once(&self) -> Result<ReactionPollOutcome, TrustError> {
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "SELECT watch.id, watch.connection_id, watch.guild_id, watch.channel_id,
                    watch.thread_id, watch.provider_message_id
             FROM discord_reaction_watches watch
             JOIN discord_connection_lifecycle lifecycle
               ON (lifecycle.factory_id, lifecycle.connection_id) =
                  (watch.factory_id, watch.connection_id)
             WHERE watch.factory_id = $1 AND watch.status = 'active'
               AND lifecycle.status = 'ready' AND lifecycle.quarantine_reason IS NULL
             ORDER BY watch.updated_at, watch.id LIMIT 1",
        )
        .bind(factory_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(ReactionPollOutcome::Idle);
        };
        let watch_id: Uuid = row.try_get("id")?;
        let connection_id: String = row.try_get("connection_id")?;
        let thread_id: String = row.try_get("thread_id")?;
        let destination = MessageDestination {
            guild_id: row.try_get("guild_id")?,
            channel_id: row.try_get("channel_id")?,
            thread_id: (!thread_id.is_empty()).then_some(thread_id),
        };
        let message_id: String = row.try_get("provider_message_id")?;
        if !self
            .connections
            .destination_allowed(&connection_id, &destination)
            .await?
        {
            self.set_watch_outcome(factory_id, watch_id, "destination_not_allowed")
                .await?;
            return Ok(ReactionPollOutcome::Advanced);
        }
        let credential = self.connections.credential(&connection_id).await?;
        let target = destination
            .thread_id
            .as_deref()
            .unwrap_or(&destination.channel_id);
        if self
            .api
            .verify_message(&credential, target, &message_id)
            .await
            .is_err()
        {
            self.set_watch_outcome(factory_id, watch_id, "message_rejected")
                .await?;
            return Ok(ReactionPollOutcome::Advanced);
        }
        let mut advanced = false;
        for emoji in [APPROVE, REJECT] {
            let users = self
                .api
                .reaction_users(&credential, target, &message_id, emoji)
                .await?;
            for user in users {
                advanced |= self
                    .record_reaction(
                        factory_id,
                        &connection_id,
                        &destination,
                        &message_id,
                        emoji,
                        user,
                    )
                    .await?;
            }
        }
        self.set_watch_outcome(factory_id, watch_id, "polled")
            .await?;
        Ok(if advanced {
            ReactionPollOutcome::Advanced
        } else {
            ReactionPollOutcome::Idle
        })
    }

    async fn record_reaction(
        &self,
        factory_id: Uuid,
        connection_id: &str,
        destination: &MessageDestination,
        message_id: &str,
        emoji: &str,
        user: DiscordReactionUser,
    ) -> Result<bool, TrustError> {
        let link = if user.bot || user.system {
            None
        } else {
            sqlx::query(
                "SELECT human_identity_id FROM provider_identity_links
                 WHERE factory_id = $1 AND provider = 'discord' AND provider_subject = $2
                   AND lifecycle_state = 'active'",
            )
            .bind(factory_id)
            .bind(&user.user_id)
            .fetch_optional(&self.pool)
            .await?
        };
        let human_identity_id: Option<Uuid> = link
            .as_ref()
            .map(|row| row.try_get("human_identity_id"))
            .transpose()?;
        let (trusted, outcome) = if user.bot || user.system {
            (false, "provider_automation")
        } else if human_identity_id.is_some() {
            (true, "trusted")
        } else {
            let revoked: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM provider_identity_links
                 WHERE factory_id = $1 AND provider = 'discord' AND provider_subject = $2
                   AND lifecycle_state = 'revoked')",
            )
            .bind(factory_id)
            .bind(&user.user_id)
            .fetch_one(&self.pool)
            .await?;
            (false, if revoked { "revoked" } else { "unlinked" })
        };
        let stable = format!("{connection_id}\0{message_id}\0{emoji}\0{}", user.user_id);
        let interaction_id = hex(&Sha256::digest(stable.as_bytes()));
        let inserted = sqlx::query(
            "INSERT INTO provider_interactions
             (id, provider, connection_id, provider_interaction_id,
              provider_message_id, guild_id, channel_id, thread_id,
              provider_subject, kind, outcome, emoji, human_identity_id, trusted, factory_id)
             VALUES ($1, 'discord', $2, $3, $4, $5, $6, $7, $8,
                     'reaction', $9, $10, $11, $12, $13)
             ON CONFLICT (factory_id, provider, connection_id, provider_interaction_id) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(connection_id)
        .bind(interaction_id)
        .bind(message_id)
        .bind(&destination.guild_id)
        .bind(&destination.channel_id)
        .bind(destination.thread_id.as_deref())
        .bind(&user.user_id)
        .bind(outcome)
        .bind(emoji)
        .bind(human_identity_id)
        .bind(trusted)
        .bind(factory_id)
        .execute(&self.pool)
        .await?;
        Ok(inserted.rows_affected() == 1)
    }

    async fn set_watch_outcome(
        &self,
        factory_id: Uuid,
        id: Uuid,
        outcome: &str,
    ) -> Result<(), TrustError> {
        sqlx::query(
            "UPDATE discord_reaction_watches
             SET last_outcome = $3, updated_at = now()
             WHERE factory_id = $1 AND id = $2",
        )
        .bind(factory_id)
        .bind(id)
        .bind(outcome)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

async fn decode<T: for<'de> Deserialize<'de>>(
    response: reqwest::Response,
) -> Result<T, TrustError> {
    if !response.status().is_success() {
        return Err(status_error(response.status()));
    }
    response
        .json()
        .await
        .map_err(|_| TrustError::InvalidProviderResponse)
}

fn status_error(status: StatusCode) -> TrustError {
    if matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN) {
        TrustError::ProviderRejected
    } else if status == StatusCode::NOT_FOUND {
        TrustError::ProviderObjectNotFound
    } else {
        TrustError::ProviderUnavailable
    }
}

fn snowflake(value: &str) -> Result<(), TrustError> {
    if (1..=20).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit()) {
        Ok(())
    } else {
        Err(TrustError::InvalidInput)
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Debug, Error)]
pub enum TrustError {
    #[error("the enabled default Factory scope is absent or invalid")]
    FactoryScopeUnavailable,
    #[error("Discord trust input is invalid")]
    InvalidInput,
    #[error("Discord identity conflicts with an existing link")]
    IdentityConflict,
    #[error("Discord identity link was not found")]
    IdentityNotFound,
    #[error("Discord provider identity did not match")]
    ProviderIdentityMismatch,
    #[error("Discord account is an automation identity")]
    AutomationIdentity,
    #[error("Discord destination is not allowed")]
    DestinationNotAllowed,
    #[error("Discord reaction watch conflicts with an existing message watch")]
    WatchConflict,
    #[error("Discord message was rejected")]
    MessageRejected,
    #[error("Discord provider rejected the request")]
    ProviderRejected,
    #[error("Discord provider object was not found")]
    ProviderObjectNotFound,
    #[error("Discord provider is unavailable")]
    ProviderUnavailable,
    #[error("Discord returned an invalid response")]
    InvalidProviderResponse,
    #[error("Discord connection failed")]
    Connection(#[from] super::DiscordError),
    #[error("Discord trust persistence failed")]
    Database(#[from] sqlx::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn immutable_identifiers_and_decision_emoji_are_strict() {
        assert!(snowflake("123456789").is_ok());
        assert!(snowflake("name").is_err());
        assert_eq!(hex(&Sha256::digest(b"stable")).len(), 64);
        assert_ne!(APPROVE, REJECT);
    }

    #[derive(Clone, Default)]
    struct MockDiscord;

    impl DiscordControlPort for MockDiscord {
        async fn verify_credential(
            &self,
            _credential: &DiscordCredential,
        ) -> Result<super::super::VerifiedDiscordApplication, super::super::DiscordError> {
            Ok(super::super::VerifiedDiscordApplication {
                application_id: "42".into(),
                public_key: [7; 32],
            })
        }

        async fn verify_destination(
            &self,
            _credential: &DiscordCredential,
            _destination: &MessageDestination,
        ) -> Result<(), super::super::DiscordError> {
            Ok(())
        }
    }

    impl DiscordReactionPort for MockDiscord {
        async fn verify_human(
            &self,
            _credential: &DiscordCredential,
            _guild_id: &str,
            user_id: &str,
        ) -> Result<VerifiedDiscordHuman, TrustError> {
            if user_id == "999" {
                return Err(TrustError::AutomationIdentity);
            }
            Ok(VerifiedDiscordHuman {
                user_id: user_id.into(),
                provenance: "discord.guild-member.v10",
            })
        }

        async fn verify_message(
            &self,
            _credential: &DiscordCredential,
            _target_id: &str,
            _message_id: &str,
        ) -> Result<(), TrustError> {
            Ok(())
        }

        async fn seed_decision_reactions(
            &self,
            _credential: &DiscordCredential,
            _target_id: &str,
            _message_id: &str,
        ) -> Result<(), TrustError> {
            Ok(())
        }

        async fn reaction_users(
            &self,
            _credential: &DiscordCredential,
            _target_id: &str,
            _message_id: &str,
            emoji: &str,
        ) -> Result<Vec<DiscordReactionUser>, TrustError> {
            if emoji != APPROVE {
                return Ok(Vec::new());
            }
            Ok(vec![
                DiscordReactionUser {
                    user_id: "123".into(),
                    bot: false,
                    system: false,
                },
                DiscordReactionUser {
                    user_id: "777".into(),
                    bot: false,
                    system: false,
                },
                DiscordReactionUser {
                    user_id: "999".into(),
                    bot: true,
                    system: false,
                },
            ])
        }
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn trusted_reactions_are_verified_deduplicated_and_restart_safe(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let destination = MessageDestination {
            guild_id: "456".into(),
            channel_id: "789".into(),
            thread_id: None,
        };
        let connections =
            DiscordConnectionService::new(pool.clone(), MockDiscord, directory.path().into());
        connections
            .configure(
                "production",
                super::super::ConfigureDiscordConnection {
                    bot_token: "generated-at-runtime".into(),
                    destinations: vec![destination.clone()],
                },
            )
            .await
            .unwrap();
        let service =
            DiscordReactionService::new(pool.clone(), MockDiscord, directory.path().into());
        let human = service.create_human("Operator").await.unwrap();
        service
            .link(human, "production", "456", "123")
            .await
            .unwrap();
        assert!(matches!(
            service.link(human, "production", "456", "999").await,
            Err(TrustError::AutomationIdentity)
        ));

        let watch = service
            .create_watch("production", destination.clone(), "1001")
            .await
            .unwrap();
        assert_eq!(
            watch,
            service
                .create_watch("production", destination.clone(), "1001")
                .await
                .unwrap()
        );
        assert_eq!(
            service.poll_once().await.unwrap(),
            ReactionPollOutcome::Advanced
        );
        assert_eq!(
            service.poll_once().await.unwrap(),
            ReactionPollOutcome::Idle
        );
        let interactions = service.recent_interactions(100).await.unwrap();
        assert_eq!(interactions.len(), 3);
        assert!(
            interactions
                .iter()
                .any(|item| item.trusted && item.outcome == "trusted")
        );
        assert!(
            interactions
                .iter()
                .any(|item| !item.trusted && item.outcome == "unlinked")
        );
        assert!(
            interactions
                .iter()
                .any(|item| !item.trusted && item.outcome == "provider_automation")
        );

        service.revoke(human, "123").await.unwrap();
        service
            .create_watch("production", destination, "1002")
            .await
            .unwrap();
        let first = service.poll_once().await.unwrap();
        let second = service.poll_once().await.unwrap();
        assert!(matches!(
            (first, second),
            (ReactionPollOutcome::Advanced, _) | (_, ReactionPollOutcome::Advanced)
        ));
        assert!(
            service
                .recent_interactions(100)
                .await
                .unwrap()
                .iter()
                .any(|item| item.provider_message_id == "1002"
                    && item.provider_subject == "123"
                    && item.outcome == "revoked"
                    && !item.trusted)
        );

        let restarted = DiscordReactionService::new(pool, MockDiscord, directory.path().into());
        assert_eq!(
            restarted.poll_once().await.unwrap(),
            ReactionPollOutcome::Idle
        );
        assert_eq!(restarted.recent_interactions(100).await.unwrap().len(), 6);
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn interaction_identity_is_idempotent_and_active_link_is_unique(pool: PgPool) {
        let first = Uuid::now_v7();
        let second = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO human_identities (id, display_name) VALUES ($1, 'one'), ($2, 'two')",
        )
        .bind(first)
        .bind(second)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO discord_connection_lifecycle(connection_id, status)
             VALUES ('production', 'ready')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO provider_identity_links
             (provider, provider_subject, human_identity_id, connection_id, guild_id,
              lifecycle_state, verification_provenance, verified_at)
             VALUES ('discord', '123', $1, 'production', '456', 'active', 'test', now())",
        )
        .bind(first)
        .execute(&pool)
        .await
        .unwrap();
        assert!(
            sqlx::query(
                "INSERT INTO provider_identity_links
             (provider, provider_subject, human_identity_id, connection_id, guild_id,
              lifecycle_state, verification_provenance, verified_at)
             VALUES ('discord', '123', $1, 'production', '456', 'active', 'test', now())",
            )
            .bind(second)
            .execute(&pool)
            .await
            .is_err()
        );
    }
}
