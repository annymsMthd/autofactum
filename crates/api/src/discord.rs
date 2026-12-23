use std::{path::PathBuf, sync::Arc};

use autofactum_discord_adapter::{
    ConfigureDiscordConnection, DiscordConnectionService, DiscordError, HttpDiscordApi,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use uuid::Uuid;

#[derive(Clone)]
pub struct DiscordApiState {
    pool: PgPool,
    service: Arc<DiscordConnectionService<HttpDiscordApi>>,
}

impl DiscordApiState {
    pub fn new(pool: PgPool, secret_directory: PathBuf) -> anyhow::Result<Self> {
        let api = HttpDiscordApi::new().map_err(anyhow::Error::msg)?;
        Ok(Self {
            service: Arc::new(DiscordConnectionService::new(
                pool.clone(),
                api,
                secret_directory,
            )),
            pool,
        })
    }

    pub async fn readiness(&self) -> Result<Value, DiscordApiError> {
        let rows = sqlx::query(
            "SELECT connection_id FROM discord_connection_lifecycle
             UNION SELECT id AS connection_id FROM discord_connections
             ORDER BY connection_id",
        )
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
}

pub fn router(state: DiscordApiState) -> Router {
    Router::new()
        .route("/discord", get(factory_floor_discord))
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
        .with_state(state)
}

async fn factory_floor_discord() -> Html<&'static str> {
    Html(include_str!("../assets/discord.html"))
}

async fn list_connections(
    State(state): State<DiscordApiState>,
) -> Result<Json<Value>, DiscordApiError> {
    let rows = sqlx::query(
        "SELECT connection_id FROM discord_connection_lifecycle
         UNION SELECT id AS connection_id FROM discord_connections
         ORDER BY connection_id",
    )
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
    let previous: Option<String> = sqlx::query_scalar(
        "SELECT status FROM discord_connection_lifecycle WHERE connection_id = $1",
    )
    .bind(connection_id)
    .fetch_optional(&state.pool)
    .await?;

    if rotating {
        if previous.as_deref() != Some("ready") && previous.as_deref() != Some("invalid") {
            return Err(DiscordApiError::Conflict(
                "Discord connection is not available for rotation".into(),
            ));
        }
        set_lifecycle(&state.pool, connection_id, "rotating").await?;
    }

    match state.service.configure(connection_id, request).await {
        Ok(_) => {
            set_lifecycle(&state.pool, connection_id, "ready").await?;
            Ok(Json(connection_settings(state, connection_id).await?))
        }
        Err(error) => {
            if rotating && let Some(previous) = previous {
                set_lifecycle(&state.pool, connection_id, &previous).await?;
            }
            Err(error.into())
        }
    }
}

async fn disconnect_connection(
    State(state): State<DiscordApiState>,
    Path(connection_id): Path<String>,
) -> Result<Json<Value>, DiscordApiError> {
    state.service.disconnect(&connection_id).await?;
    set_lifecycle(&state.pool, &connection_id, "disconnected").await?;
    Ok(Json(connection_settings(&state, &connection_id).await?))
}

async fn connection_settings(
    state: &DiscordApiState,
    connection_id: &str,
) -> Result<Value, DiscordApiError> {
    let lifecycle: Option<String> = sqlx::query_scalar(
        "SELECT status FROM discord_connection_lifecycle WHERE connection_id = $1",
    )
    .bind(connection_id)
    .fetch_optional(&state.pool)
    .await?;

    let settings = state.service.settings(connection_id).await?;
    let mut value = serde_json::to_value(settings)?;
    if matches!(lifecycle.as_deref(), Some("rotating" | "disconnected")) {
        value["status"] = json!(lifecycle);
    } else if value["status"] == "invalid" {
        set_lifecycle(&state.pool, connection_id, "invalid").await?;
    }
    Ok(value)
}

async fn set_lifecycle(
    pool: &PgPool,
    connection_id: &str,
    status: &str,
) -> Result<(), DiscordApiError> {
    sqlx::query(
        "INSERT INTO discord_connection_lifecycle (connection_id, status)
         VALUES ($1, $2)
         ON CONFLICT (connection_id) DO UPDATE SET
            status = EXCLUDED.status, updated_at = now()",
    )
    .bind(connection_id)
    .bind(status)
    .execute(pool)
    .await?;
    Ok(())
}

async fn run_deliveries(
    State(state): State<DiscordApiState>,
    Path(run_id): Path<String>,
) -> Result<Json<Value>, DiscordApiError> {
    let run_id = Uuid::parse_str(&run_id)
        .map_err(|_| DiscordApiError::BadRequest("run identifier is invalid".into()))?;
    let rows = sqlx::query(
        "SELECT node_id, provider, connection_id, destination, request_sha256,
                status, provider_message_id, created_at, updated_at
         FROM provider_deliveries
         WHERE run_id = $1
         ORDER BY created_at, id",
    )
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

    #[test]
    fn management_page_uses_api_field_names_and_handles_text_errors() {
        let page = include_str!("../assets/discord.html");
        assert!(page.contains("['guildId','Guild ID']"));
        assert!(page.contains("['channelId','Channel ID']"));
        assert!(page.contains("['threadId','Thread ID (optional)']"));
        assert!(page.contains("response.text()"));
        assert!(!page.contains("['guild_id','Guild ID']"));
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn disconnected_tombstone_is_distinct_from_never_configured(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let state = DiscordApiState::new(pool.clone(), directory.path().into()).unwrap();
        set_lifecycle(&pool, "production", "disconnected")
            .await
            .unwrap();
        let disconnected = connection_settings(&state, "production").await.unwrap();
        let absent = connection_settings(&state, "other").await.unwrap();
        assert_eq!(disconnected["status"], "disconnected");
        assert_eq!(absent["status"], "not_configured");
        assert!(disconnected.get("bot_token").is_none());
    }
}
