use std::{path::PathBuf, sync::Arc};

use autofactum_discord_adapter::{
    ConfigureDiscordConnection, DiscordConnectionService, DiscordError, DiscordReactionService,
    HttpDiscordApi, MessageDestination, TrustError,
};
use autofactum_storage::PgRunRepository;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use uuid::Uuid;

#[derive(Clone)]
pub struct DiscordApiState {
    pool: PgPool,
    repository: PgRunRepository,
    service: Arc<DiscordConnectionService<HttpDiscordApi>>,
    trust: Arc<DiscordReactionService<HttpDiscordApi>>,
}

impl DiscordApiState {
    pub fn new(
        pool: PgPool,
        secret_directory: PathBuf,
        repository: PgRunRepository,
    ) -> anyhow::Result<Self> {
        let api = HttpDiscordApi::new().map_err(anyhow::Error::msg)?;
        Ok(Self {
            service: Arc::new(DiscordConnectionService::new_with_repository(
                pool.clone(),
                api.clone(),
                secret_directory.clone(),
                repository.clone(),
            )),
            trust: Arc::new(DiscordReactionService::new_with_repository(
                pool.clone(),
                api,
                secret_directory,
                repository.clone(),
            )),
            repository,
            pool,
        })
    }

    pub async fn readiness(&self) -> Result<Value, DiscordApiError> {
        let factory_id = default_factory_id(&self.repository).await?;
        let rows = sqlx::query(
            "SELECT connection_id FROM discord_connection_lifecycle
             WHERE factory_id = $1 AND quarantine_reason IS NULL
             ORDER BY connection_id",
        )
        .bind(factory_id)
        .fetch_all(&self.pool)
        .await?;
        if rows.is_empty() {
            return Ok(json!({"status": "not_configured", "connections": []}));
        }

        let mut connections = Vec::with_capacity(rows.len());
        for row in rows {
            let connection_id: String = row.try_get("connection_id")?;
            connections.push(connection_settings(self, &connection_id).await?);
        }
        let statuses = connections
            .iter()
            .filter_map(|connection| connection["status"].as_str())
            .collect::<Vec<_>>();
        let status = if statuses.contains(&"rotating") {
            "rotating"
        } else if statuses.contains(&"invalid") {
            "invalid"
        } else if statuses.contains(&"ready") {
            "ready"
        } else if statuses.contains(&"disconnected") {
            "disconnected"
        } else {
            "not_configured"
        };
        Ok(json!({"status": status, "connections": connections}))
    }

    pub async fn reconcile_startup(&self) -> Result<(), DiscordApiError> {
        self.service.reconcile_disconnected_secrets().await?;
        Ok(())
    }
}

pub fn router(state: DiscordApiState) -> Router {
    Router::new()
        .route("/v1/discord/connections", get(list_connections))
        .route(
            "/v1/discord/connections/{connection_id}",
            get(get_connection)
                .put(configure_connection)
                .delete(disconnect_connection),
        )
        .route(
            "/v1/discord/connections/{connection_id}/rotate",
            post(rotate_connection),
        )
        .route("/v1/runs/{run_id}/deliveries", get(run_deliveries))
        .route("/v1/discord/humans", get(list_humans).post(create_human))
        .route("/v1/discord/identity-links", get(list_identity_links))
        .route(
            "/v1/discord/humans/{human_id}/discord/{user_id}",
            put(link_identity).delete(revoke_identity),
        )
        .route(
            "/v1/discord/humans/{human_id}/discord/{user_id}/reverify",
            post(reverify_identity),
        )
        .route(
            "/v1/discord/reaction-watches",
            get(list_reaction_watches).post(create_reaction_watch),
        )
        .route("/v1/discord/interactions", get(list_interactions))
        .with_state(state)
}

pub(super) async fn list_connections(
    State(state): State<DiscordApiState>,
) -> Result<Json<Value>, DiscordApiError> {
    let factory_id = default_factory_id(&state.repository).await?;
    let rows = sqlx::query(
        "SELECT connection_id FROM discord_connection_lifecycle WHERE factory_id = $1
         UNION SELECT id AS connection_id FROM discord_connections WHERE factory_id = $1
         ORDER BY connection_id",
    )
    .bind(factory_id)
    .fetch_all(&state.pool)
    .await?;

    let mut connections = Vec::with_capacity(rows.len());
    for row in rows {
        let connection_id: String = row.try_get("connection_id")?;
        connections.push(connection_settings(&state, &connection_id).await?);
    }
    Ok(Json(json!({"connections": connections})))
}

async fn get_connection(
    State(state): State<DiscordApiState>,
    Path(connection_id): Path<String>,
) -> Result<Json<Value>, DiscordApiError> {
    Ok(Json(connection_settings(&state, &connection_id).await?))
}

async fn configure_connection(
    State(state): State<DiscordApiState>,
    Path(connection_id): Path<String>,
    Json(request): Json<ConfigureDiscordConnection>,
) -> Result<Json<Value>, DiscordApiError> {
    configure(&state, &connection_id, request, false).await
}

async fn rotate_connection(
    State(state): State<DiscordApiState>,
    Path(connection_id): Path<String>,
    Json(request): Json<ConfigureDiscordConnection>,
) -> Result<Json<Value>, DiscordApiError> {
    configure(&state, &connection_id, request, true).await
}

async fn configure(
    state: &DiscordApiState,
    connection_id: &str,
    request: ConfigureDiscordConnection,
    rotating: bool,
) -> Result<Json<Value>, DiscordApiError> {
    let factory_id = default_factory_id(&state.repository).await?;
    let previous: Option<String> = sqlx::query_scalar(
        "SELECT status FROM discord_connection_lifecycle
         WHERE factory_id = $1 AND connection_id = $2 AND quarantine_reason IS NULL",
    )
    .bind(factory_id)
    .bind(connection_id)
    .fetch_optional(&state.pool)
    .await?;

    if rotating && previous.as_deref() != Some("ready") && previous.as_deref() != Some("invalid") {
        return Err(DiscordApiError::Conflict(
            "Discord connection is not available for rotation".into(),
        ));
    }

    state.service.configure(connection_id, request).await?;
    Ok(Json(connection_settings(state, connection_id).await?))
}

async fn disconnect_connection(
    State(state): State<DiscordApiState>,
    Path(connection_id): Path<String>,
) -> Result<Json<Value>, DiscordApiError> {
    state.service.disconnect(&connection_id).await?;
    Ok(Json(connection_settings(&state, &connection_id).await?))
}

async fn connection_settings(
    state: &DiscordApiState,
    connection_id: &str,
) -> Result<Value, DiscordApiError> {
    let factory_id = default_factory_id(&state.repository).await?;
    let lifecycle = sqlx::query(
        "SELECT status, quarantine_reason FROM discord_connection_lifecycle
         WHERE factory_id = $1 AND connection_id = $2",
    )
    .bind(factory_id)
    .bind(connection_id)
    .fetch_optional(&state.pool)
    .await?;
    if let Some(row) = lifecycle.as_ref() {
        let quarantine_reason: Option<String> = row.try_get("quarantine_reason")?;
        if quarantine_reason.is_some() {
            return Ok(json!({
                "id": connection_id,
                "status": row.try_get::<String, _>("status")?,
                "quarantined": true
            }));
        }
    }

    let settings = state.service.settings(connection_id).await?;
    let mut value = serde_json::to_value(settings)?;
    if let Some(row) = lifecycle {
        let status: String = row.try_get("status")?;
        if matches!(status.as_str(), "rotating" | "disconnected") {
            value["status"] = json!(status);
        }
    }
    Ok(value)
}

async fn default_factory_id(repository: &PgRunRepository) -> Result<Uuid, DiscordApiError> {
    repository
        .factory_id()
        .await
        .map(|id| id.into_uuid())
        .map_err(|_| DiscordApiError::Discord(DiscordError::FactoryScopeUnavailable))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CreateHumanRequest {
    display_name: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct IdentityLinkRequest {
    connection: String,
    guild_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ReactionWatchRequest {
    connection: String,
    guild_id: String,
    channel_id: String,
    #[serde(default)]
    thread_id: Option<String>,
    message_id: String,
}

async fn list_humans(State(state): State<DiscordApiState>) -> Result<Json<Value>, DiscordApiError> {
    Ok(Json(json!({"humans": state.trust.list_humans().await?})))
}

async fn create_human(
    State(state): State<DiscordApiState>,
    Json(request): Json<CreateHumanRequest>,
) -> Result<(StatusCode, Json<Value>), DiscordApiError> {
    let id = state.trust.create_human(&request.display_name).await?;
    Ok((StatusCode::CREATED, Json(json!({"id": id}))))
}

async fn list_identity_links(
    State(state): State<DiscordApiState>,
) -> Result<Json<Value>, DiscordApiError> {
    Ok(Json(json!({"links": state.trust.list_links().await?})))
}

async fn link_identity(
    State(state): State<DiscordApiState>,
    Path((human_id, user_id)): Path<(String, String)>,
    Json(request): Json<IdentityLinkRequest>,
) -> Result<Json<Value>, DiscordApiError> {
    let human_id = parse_uuid(&human_id)?;
    state
        .trust
        .link(human_id, &request.connection, &request.guild_id, &user_id)
        .await?;
    Ok(Json(json!({"status": "active"})))
}

async fn reverify_identity(
    State(state): State<DiscordApiState>,
    Path((human_id, user_id)): Path<(String, String)>,
    Json(request): Json<IdentityLinkRequest>,
) -> Result<Json<Value>, DiscordApiError> {
    let human_id = parse_uuid(&human_id)?;
    state
        .trust
        .reverify(human_id, &request.connection, &request.guild_id, &user_id)
        .await?;
    Ok(Json(json!({"status": "active"})))
}

async fn revoke_identity(
    State(state): State<DiscordApiState>,
    Path((human_id, user_id)): Path<(String, String)>,
) -> Result<Json<Value>, DiscordApiError> {
    state.trust.revoke(parse_uuid(&human_id)?, &user_id).await?;
    Ok(Json(json!({"status": "revoked"})))
}

async fn list_reaction_watches(
    State(state): State<DiscordApiState>,
) -> Result<Json<Value>, DiscordApiError> {
    Ok(Json(json!({"watches": state.trust.list_watches().await?})))
}

async fn create_reaction_watch(
    State(state): State<DiscordApiState>,
    Json(request): Json<ReactionWatchRequest>,
) -> Result<(StatusCode, Json<Value>), DiscordApiError> {
    let id = state
        .trust
        .create_watch(
            &request.connection,
            MessageDestination {
                guild_id: request.guild_id,
                channel_id: request.channel_id,
                thread_id: request.thread_id.filter(|value| !value.is_empty()),
            },
            &request.message_id,
        )
        .await?;
    Ok((StatusCode::CREATED, Json(json!({"id": id}))))
}

async fn list_interactions(
    State(state): State<DiscordApiState>,
) -> Result<Json<Value>, DiscordApiError> {
    Ok(Json(json!({
        "interactions": state.trust.recent_interactions(100).await?
    })))
}

fn parse_uuid(value: &str) -> Result<Uuid, DiscordApiError> {
    Uuid::parse_str(value)
        .map_err(|_| DiscordApiError::BadRequest("human identity identifier is invalid".into()))
}

async fn run_deliveries(
    State(state): State<DiscordApiState>,
    Path(run_id): Path<String>,
) -> Result<Json<Value>, DiscordApiError> {
    let run_id = Uuid::parse_str(&run_id)
        .map_err(|_| DiscordApiError::BadRequest("run identifier is invalid".into()))?;
    let factory_id = default_factory_id(&state.repository).await?;
    let rows = sqlx::query(
        "SELECT node_id, provider, connection_id, destination, request_sha256,
                status, provider_message_id, created_at, updated_at
         FROM provider_deliveries
         WHERE factory_id = $1 AND run_id = $2
         ORDER BY created_at, id",
    )
    .bind(factory_id)
    .bind(run_id)
    .fetch_all(&state.pool)
    .await?;

    let deliveries = rows
        .into_iter()
        .map(|row| -> Result<Value, sqlx::Error> {
            let digest: Vec<u8> = row.try_get("request_sha256")?;
            Ok(json!({
                "node_id": row.try_get::<String, _>("node_id")?,
                "provider": row.try_get::<String, _>("provider")?,
                "connection": row.try_get::<String, _>("connection_id")?,
                "destination": row.try_get::<Value, _>("destination")?,
                "request_sha256": hex(&digest),
                "status": row.try_get::<String, _>("status")?,
                "provider_message_id": row.try_get::<Option<String>, _>("provider_message_id")?,
            }))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(json!({"deliveries": deliveries})))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Debug, thiserror::Error)]
pub enum DiscordApiError {
    #[error("{0}")]
    BadRequest(String),
    #[error("{0}")]
    Conflict(String),
    #[error(transparent)]
    Discord(#[from] DiscordError),
    #[error(transparent)]
    Trust(#[from] TrustError),
    #[error("Discord persistence failed")]
    Database(#[from] sqlx::Error),
    #[error("Discord response encoding failed")]
    Json(#[from] serde_json::Error),
}

impl IntoResponse for DiscordApiError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::BadRequest(_) => StatusCode::BAD_REQUEST,
            Self::Conflict(_) => StatusCode::CONFLICT,
            Self::Discord(DiscordError::NotConfigured) => StatusCode::NOT_FOUND,
            Self::Trust(TrustError::IdentityNotFound | TrustError::ProviderObjectNotFound) => {
                StatusCode::NOT_FOUND
            }
            Self::Trust(TrustError::IdentityConflict | TrustError::WatchConflict) => {
                StatusCode::CONFLICT
            }
            Self::Trust(TrustError::AutomationIdentity) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::Trust(
                TrustError::InvalidInput
                | TrustError::ProviderIdentityMismatch
                | TrustError::DestinationNotAllowed
                | TrustError::MessageRejected,
            ) => StatusCode::BAD_REQUEST,
            Self::Trust(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Discord(
                DiscordError::EmptyCredential
                | DiscordError::InvalidConnectionId
                | DiscordError::InvalidDestination
                | DiscordError::EmptyDestinationAllowlist
                | DiscordError::CredentialRejected
                | DiscordError::DestinationRejected
                | DiscordError::InvalidMessage
                | DiscordError::RequestRejected(_),
            ) => StatusCode::BAD_REQUEST,
            Self::Discord(
                DiscordError::InvalidStoredCredential
                | DiscordError::FactoryScopeUnavailable
                | DiscordError::AmbiguousSecretState
                | DiscordError::InvalidResponse
                | DiscordError::Http
                | DiscordError::SecretStorage
                | DiscordError::Database(_),
            )
            | Self::Database(_)
            | Self::Json(_) => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, Json(json!({"error": self.to_string()}))).into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn disconnected_tombstone_is_distinct_from_never_configured(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let state = DiscordApiState::new(
            pool.clone(),
            directory.path().into(),
            PgRunRepository::new(pool.clone()),
        )
        .unwrap();
        let factory_id = default_factory_id(&state.repository).await.unwrap();
        sqlx::query(
            "INSERT INTO discord_connection_lifecycle
                (connection_id, status, factory_id)
             VALUES ('production', 'disconnected', $1)",
        )
        .bind(factory_id)
        .execute(&pool)
        .await
        .unwrap();
        let disconnected = connection_settings(&state, "production").await.unwrap();
        let absent = connection_settings(&state, "other").await.unwrap();
        assert_eq!(disconnected["status"], "disconnected");
        assert_eq!(absent["status"], "not_configured");
        assert!(disconnected.get("bot_token").is_none());
    }
}
