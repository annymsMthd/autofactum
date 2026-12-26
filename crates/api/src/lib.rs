#[cfg(all(unix, feature = "canary-review-decisions"))]
#[doc(hidden)]
pub mod canary_review_decisions;

#[cfg(all(unix, feature = "docker-review-rehearsal"))]
mod docker_review_rehearsal;

#[cfg(all(
    unix,
    any(
        feature = "private-review",
        feature = "canary-review-decisions",
        feature = "docker-review-rehearsal"
    )
))]
mod certificate_review;

#[cfg(all(unix, feature = "private-review"))]
pub use certificate_review::deployment::serve_private;

use std::{net::SocketAddr, path::PathBuf, str::FromStr, sync::Arc};

pub mod discord;
mod production_lines;
#[cfg(unix)]
mod review_evidence;

use autofactum_domain::{BlueprintVersionId, RunId};
use autofactum_github_adapter::{
    GithubMergeConfigure, GithubMergeSetupError, GithubMergeSetupService, GithubOutputError,
    GithubSetupError, GithubSetupService, GithubWorkflowSourceSetupService,
    StoredGithubCredentialProvider, StoredGithubWorkflowSourceCredentialProvider,
};
use autofactum_model_provider::{
    ModelProviderError, ModelProviderService,
    openclaw_a2a::{OpenClawA2aError, OpenClawA2aService},
};
use autofactum_runtime::{FixtureScheduler, SchedulerError};
use autofactum_storage::{
    AutomationSettingsRecord, DiscordApprovalScopeRecord, NewBlueprintVersion, NewRun,
    PgRunRepository, StoreError,
};
use autofactum_workflow_schema::Blueprint;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header::HOST},
    response::{IntoResponse, Redirect, Response},
    routing::{any, get, post, put},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use tower_http::services::{ServeDir, ServeFile};
use uuid::Uuid;

#[derive(Clone)]
pub struct ApiState {
    repository: PgRunRepository,
    pool: PgPool,
    github_setup: Arc<GithubSetupService>,
    github_credentials: Arc<StoredGithubCredentialProvider>,
    github_workflow_source_setup: Arc<GithubWorkflowSourceSetupService>,
    github_workflow_source_credentials: Arc<StoredGithubWorkflowSourceCredentialProvider>,
    github_merge_setup: Arc<GithubMergeSetupService>,
    model_providers: Arc<ModelProviderService>,
    openclaw_a2a: Arc<OpenClawA2aService>,
    discord: discord::DiscordApiState,
    ui_directory: PathBuf,
    #[cfg(unix)]
    evidence: Option<review_evidence::Downloads>,
}

impl ApiState {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        let repository = PgRunRepository::new(pool.clone());
        let secret_path = PathBuf::from("/var/lib/autofactum/secrets/github-app.pem");
        let github_setup = GithubSetupService::new(repository.clone(), secret_path.clone())
            .expect("GitHub setup HTTP client must initialize");
        let github_credentials =
            StoredGithubCredentialProvider::new(repository.clone(), secret_path);
        let workflow_source_secret_path =
            PathBuf::from("/var/lib/autofactum/secrets/github-workflow-source-app.pem");
        let github_workflow_source_setup = GithubWorkflowSourceSetupService::new(
            repository.clone(),
            workflow_source_secret_path.clone(),
        )
        .expect("GitHub workflow-source setup HTTP client must initialize");
        let github_workflow_source_credentials = StoredGithubWorkflowSourceCredentialProvider::new(
            repository.clone(),
            workflow_source_secret_path,
        );
        let github_merge_setup = GithubMergeSetupService::new(
            repository.clone(),
            PathBuf::from("/var/lib/autofactum/secrets/github-merge-app.pem"),
        )
        .expect("GitHub merge setup HTTP client must initialize");
        let model_providers = ModelProviderService::new(
            repository.clone(),
            PathBuf::from("/var/lib/autofactum/secrets/openai-api-key"),
        );
        let openclaw_a2a = OpenClawA2aService::new(
            repository.clone(),
            PathBuf::from("/var/lib/autofactum/secrets/openclaw-a2a-token"),
        );
        let discord = discord::DiscordApiState::new(
            pool.clone(),
            PathBuf::from("/var/lib/autofactum/secrets"),
            repository.clone(),
        )
        .expect("Discord HTTP client must initialize");
        Self {
            repository,
            pool,
            github_setup: Arc::new(github_setup),
            github_credentials: Arc::new(github_credentials),
            github_workflow_source_setup: Arc::new(github_workflow_source_setup),
            github_workflow_source_credentials: Arc::new(github_workflow_source_credentials),
            github_merge_setup: Arc::new(github_merge_setup),
            model_providers: Arc::new(model_providers),
            openclaw_a2a: Arc::new(openclaw_a2a),
            discord,
            ui_directory: PathBuf::from("/opt/autofactum/ui"),
            #[cfg(unix)]
            evidence: None,
        }
    }

    pub async fn reconcile_startup(self) -> anyhow::Result<Self> {
        self.discord.reconcile_startup().await?;
        Ok(self)
    }

    #[cfg(unix)]
    pub fn with_candidate_evidence_downloads(
        mut self,
        root: &std::path::Path,
    ) -> anyhow::Result<Self> {
        self.evidence = Some(review_evidence::Downloads::new(
            root,
            &self.ui_directory,
            self.github_credentials.clone(),
        )?);
        Ok(self)
    }

    // Not compiled into the normal API. Both fixture endpoints are fixed to
    // the same container's loopback; no caller-controlled URL or TLS override.
    #[cfg(all(unix, feature = "docker-review-rehearsal"))]
    #[doc(hidden)]
    pub async fn with_docker_review_rehearsal(
        mut self,
        root: &std::path::Path,
    ) -> anyhow::Result<Self> {
        let url = docker_review_rehearsal::start().await?;
        let credentials = StoredGithubCredentialProvider::new(
            self.repository.clone(),
            PathBuf::from("/rehearsal-key/github-app.pem"),
        )
        .with_api_base_url(url.clone());
        let provider = autofactum_github_adapter::ExactGithubPublisher::for_loopback_fixture(
            Arc::new(credentials),
            &url,
        )?;
        self.evidence = Some(review_evidence::Downloads::with_provider(
            root,
            &self.ui_directory,
            provider,
        )?);
        Ok(self)
    }

    #[must_use]
    pub fn with_ui_directory(mut self, directory: PathBuf) -> Self {
        self.ui_directory = directory;
        self
    }

    #[must_use]
    pub fn with_model_provider_service(mut self, service: ModelProviderService) -> Self {
        self.model_providers = Arc::new(service);
        self
    }

    #[must_use]
    pub fn with_openclaw_a2a_service(mut self, service: OpenClawA2aService) -> Self {
        self.openclaw_a2a = Arc::new(service);
        self
    }

    #[must_use]
    pub fn with_github_workflow_source_services(
        mut self,
        setup: GithubWorkflowSourceSetupService,
        credentials: StoredGithubWorkflowSourceCredentialProvider,
    ) -> Self {
        self.github_workflow_source_setup = Arc::new(setup);
        self.github_workflow_source_credentials = Arc::new(credentials);
        self
    }

    #[must_use]
    pub fn with_github_services(
        mut self,
        setup: GithubSetupService,
        credentials: StoredGithubCredentialProvider,
    ) -> Self {
        self.github_setup = Arc::new(setup);
        self.github_credentials = Arc::new(credentials);
        self
    }
}

pub fn router(state: ApiState) -> Router {
    let discord = discord::router(state.discord.clone());
    let production_lines = production_lines::router(state.clone());
    let index = state.ui_directory.join("index.html");
    let assets = ServeDir::new(state.ui_directory.join("assets"));
    let spa = ServeFile::new(index);
    let routes = Router::new();
    #[cfg(unix)]
    let routes = routes
        .route(
            "/v1/runs/{run_id}/review-evidence",
            get(review_evidence::catalog),
        )
        .route(
            "/v1/runs/{run_id}/review-evidence/{name}",
            get(review_evidence::download),
        )
        .route(
            "/v1/runs/{run_id}/review-evidence/{number}/{head}/{name}",
            get(review_evidence::download_exact),
        );
    routes
        .route("/health", get(health))
        .route("/ready", get(readiness))
        .route("/v1/runs", get(list_runs).post(create_run))
        .route("/v1/runs/{run_id}", get(get_run))
        .route("/v1/approvals", get(list_approvals))
        .route(
            "/v1/automation/settings",
            get(automation_settings).put(save_automation_settings),
        )
        .route(
            "/v1/github/settings",
            get(github_settings).delete(disconnect_github),
        )
        .route("/v1/github/repositories", put(set_github_repositories))
        .route(
            "/v1/github/workflow-source/settings",
            get(github_workflow_source_settings).delete(disconnect_github_workflow_source),
        )
        .route(
            "/v1/github/workflow-source/repositories",
            put(set_github_workflow_source_repositories),
        )
        .route(
            "/v1/github/workflow-source/setup/start",
            post(start_github_workflow_source_setup),
        )
        .route(
            "/v1/github/workflow-source/setup/callback",
            get(complete_github_workflow_source_manifest),
        )
        .route(
            "/v1/github/workflow-source/setup/install",
            get(complete_github_workflow_source_installation),
        )
        .route(
            "/v1/github/merge-settings",
            get(github_merge_settings)
                .put(configure_github_merge)
                .delete(disconnect_github_merge),
        )
        .route(
            "/v1/github/merge-setup/start",
            post(start_github_merge_setup),
        )
        .route(
            "/v1/github/merge-setup/callback",
            get(complete_github_merge_manifest),
        )
        .route(
            "/v1/github/merge-setup/install",
            get(complete_github_merge_installation),
        )
        .route(
            "/v1/github/merge-repositories",
            put(set_github_merge_repositories),
        )
        .route(
            "/v1/model-providers/openclaw",
            get(openclaw_a2a_settings)
                .put(configure_openclaw_a2a)
                .delete(disconnect_openclaw_a2a),
        )
        .route(
            "/v1/model-providers/openai",
            get(model_provider_settings)
                .put(configure_openai)
                .delete(disconnect_openai),
        )
        .route("/v1/model-providers/openai/model", put(set_openai_model))
        .route("/v1/github/setup/start", post(start_github_setup))
        .route("/v1/github/setup/callback", get(complete_github_manifest))
        .route(
            "/v1/github/setup/install",
            get(complete_github_installation),
        )
        .route(
            "/v1/runs/{run_id}/approvals/{node_id}",
            post(decide_approval),
        )
        .route("/v1/{*unmatched}", any(api_not_found))
        .nest_service("/assets", assets)
        .with_state(state)
        .merge(discord)
        .merge(production_lines)
        .fallback_service(spa)
}

// Use a separate read router, not the ordinary API behind an ingress filter:
// peers on the rehearsal network must not reach the normal approval handler.
#[cfg(all(unix, feature = "docker-review-rehearsal"))]
#[doc(hidden)]
pub async fn serve_docker_review_rehearsal(
    state: ApiState,
    address: SocketAddr,
    run: Uuid,
    candidate_root: std::path::PathBuf,
    evidence: autofactum_worker::OfflineDockerEvidenceConfig,
) -> anyhow::Result<()> {
    let index = state.ui_directory.join("index.html");
    let discord = Router::new()
        .route("/v1/discord/connections", get(discord::list_connections))
        .with_state(state.discord.clone());
    let app = Router::new()
        .route("/health", get(health))
        .route("/v1/runs", get(list_runs))
        .route("/v1/runs/{run_id}", get(get_run))
        .route("/v1/approvals", get(list_approvals))
        .route("/v1/automation/settings", get(automation_settings))
        .route("/v1/github/settings", get(github_settings))
        .route(
            "/v1/github/workflow-source/settings",
            get(github_workflow_source_settings),
        )
        .route("/v1/github/merge-settings", get(github_merge_settings))
        .route("/v1/model-providers/openai", get(model_provider_settings))
        .route("/v1/model-providers/openclaw", get(openclaw_a2a_settings))
        .route(
            "/v1/runs/{run_id}/review-evidence",
            get(review_evidence::catalog),
        )
        .route(
            "/v1/runs/{run_id}/review-evidence/{name}",
            get(review_evidence::download),
        )
        .route(
            "/v1/runs/{run_id}/review-evidence/{number}/{head}/{name}",
            get(review_evidence::download_exact),
        )
        .route("/v1/{*unmatched}", any(api_not_found))
        .nest_service("/assets", ServeDir::new(state.ui_directory.join("assets")))
        .fallback_service(ServeFile::new(index))
        .with_state(state.clone())
        .merge(discord);
    let listener = tokio::net::TcpListener::bind(address).await?;
    let (socket, decisions) =
        certificate_review::deployment_socket(state.repository, run, candidate_root, evidence)?;
    tokio::try_join!(axum::serve(listener, app), axum::serve(socket, decisions))?;
    Ok(())
}

pub async fn serve(state: ApiState, address: SocketAddr) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(address).await?;
    axum::serve(listener, router(state)).await?;
    Ok(())
}

async fn health() -> Json<Value> {
    Json(json!({"status": "ok"}))
}

async fn api_not_found() -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"error": "API route not found"})),
    )
}

struct AutomationCredentialCoverage {
    source_covers: bool,
    target_covers: bool,
    separated: bool,
}

fn ready_status(ready: bool) -> &'static str {
    if ready { "ready" } else { "not_ready" }
}

impl AutomationCredentialCoverage {
    fn status(
        &self,
        settings: &AutomationSettingsRecord,
        source_healthy: bool,
        target_healthy: bool,
    ) -> (&'static str, Value) {
        let source_ready = self.source_covers && source_healthy;
        let target_ready = self.target_covers && target_healthy;
        (
            ready_status(source_ready && target_ready && self.separated),
            json!({
                "workflow_source": {
                    "status": ready_status(source_ready),
                    "repository": settings.workflow_repository,
                },
                "target_publication": {
                    "status": ready_status(target_ready),
                    "repository": settings.target_repository,
                },
                "separated": self.separated,
            }),
        )
    }
}

async fn automation_credential_coverage(
    repository: &PgRunRepository,
    settings: &AutomationSettingsRecord,
) -> Result<AutomationCredentialCoverage, StoreError> {
    let source = repository
        .load_github_workflow_source_app_connection()
        .await?;
    let target = repository.load_github_app_connection().await?;
    let source_covers = source.as_ref().is_some_and(|connection| {
        connection.installation_id.is_some()
            && connection
                .repositories
                .contains(&settings.workflow_repository)
    });
    let target_covers = target.as_ref().is_some_and(|connection| {
        connection.installation_id.is_some()
            && connection
                .repositories
                .contains(&settings.target_repository)
    });
    let separated = source
        .as_ref()
        .zip(target.as_ref())
        .is_some_and(|(source, target)| {
            source.app_id != target.app_id && source.pem_sha256 != target.pem_sha256
        });
    Ok(AutomationCredentialCoverage {
        source_covers,
        target_covers,
        separated,
    })
}

async fn readiness(State(state): State<ApiState>) -> Result<Response, ApiError> {
    sqlx::query("SELECT 1").execute(&state.pool).await?;

    let automation = state.repository.load_automation_settings().await?;
    let target_repository = automation
        .as_ref()
        .map(|settings| settings.target_repository.as_str());
    let (github, github_ready) = match state.github_setup.local_settings().await {
        Ok(settings) if settings.status == "ready" => {
            match state.github_credentials.health(target_repository).await {
                Ok(health) => (serde_json::to_value(health)?, true),
                Err(_) => (json!({"status": "invalid"}), false),
            }
        }
        Ok(settings) => (json!({"status": settings.status}), false),
        Err(_) => (json!({"status": "invalid"}), false),
    };
    let (github_workflow_source, workflow_source_ready) =
        match state.github_workflow_source_setup.local_settings().await {
            Ok(settings) if settings.status == "ready" => {
                match state.github_workflow_source_credentials.health().await {
                    Ok(health) => (serde_json::to_value(health)?, true),
                    Err(_) => (json!({"status": "invalid"}), false),
                }
            }
            Ok(settings) => (json!({"status": settings.status}), false),
            Err(_) => (json!({"status": "invalid"}), false),
        };
    let github_merge = state.github_merge_setup.settings().await?;
    let model_provider = state.model_providers.settings().await?;
    let openclaw = state.openclaw_a2a.settings().await?;
    let discord = state.discord.readiness().await?;
    let discord_status = discord["status"].as_str().unwrap_or("invalid");
    let process_ready = model_provider.status != "invalid"
        && openclaw.status != "invalid"
        && !matches!(discord_status, "invalid" | "rotating")
        && github_merge.status != "invalid";
    let (automation_status, credential_roles) = match automation.as_ref() {
        None => ("not_configured", json!({})),
        Some(settings) => automation_credential_coverage(&state.repository, settings)
            .await?
            .status(settings, workflow_source_ready, github_ready),
    };
    // This endpoint is the container/service readiness probe. Credential-role
    // readiness remains visible below and is enforced by the worker before any
    // issue query or Run mutation, but it must not deadlock staged restore or
    // credential onboarding by preventing the API from becoming available.
    let ready = process_ready;
    let status = if ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    Ok((
        status,
        Json(json!({
            "status": if ready { "ready" } else { "not_ready" },
            "process_status": if process_ready { "ready" } else { "not_ready" },
            "github": github,
            "github_workflow_source": github_workflow_source,
            "github_merge": github_merge,
            "model_provider": model_provider,
            "openclaw": openclaw,
            "discord": discord,
            "automation": {
                "status": automation_status,
                "credential_roles": credential_roles,
            },
        })),
    )
        .into_response())
}

async fn automation_settings(State(state): State<ApiState>) -> Result<Json<Value>, ApiError> {
    let value = match state.repository.load_automation_settings().await? {
        Some(settings) => {
            let coverage = automation_credential_coverage(&state.repository, &settings).await?;
            let source_healthy = coverage.source_covers
                && state
                    .github_workflow_source_credentials
                    .health()
                    .await
                    .is_ok();
            let target_healthy = coverage.target_covers
                && state
                    .github_credentials
                    .health(Some(&settings.target_repository))
                    .await
                    .is_ok();
            let (status, credential_roles) =
                coverage.status(&settings, source_healthy, target_healthy);
            let mut value = serde_json::to_value(settings)?;
            let object = value
                .as_object_mut()
                .expect("automation settings serialize as an object");
            object.insert("status".into(), json!(status));
            object.insert("credential_roles".into(), credential_roles);
            value
        }
        None => json!({"status": "not_configured"}),
    };
    Ok(Json(value))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveAutomationSettingsRequest {
    target_repository: String,
    workflow_repository: String,
    workflow_path: String,
    workflow_ref: String,
    approval_scope: Option<DiscordApprovalScopeRequest>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DiscordApprovalScopeRequest {
    connection: String,
    guild_id: String,
    channel_id: String,
    #[serde(default)]
    thread_id: Option<String>,
}

async fn save_automation_settings(
    State(state): State<ApiState>,
    Json(request): Json<SaveAutomationSettingsRequest>,
) -> Result<Json<Value>, ApiError> {
    let valid_repository = |value: &str| {
        let parts = value.split('/').collect::<Vec<_>>();
        parts.len() == 2
            && parts.iter().all(|part| !part.is_empty())
            && value
                .chars()
                .all(|character| character.is_ascii_alphanumeric() || ".-_/".contains(character))
    };
    if !valid_repository(&request.target_repository)
        || !valid_repository(&request.workflow_repository)
        || request.workflow_path.is_empty()
        || request.workflow_path.starts_with('/')
        || request
            .workflow_path
            .split('/')
            .any(|part| part == ".." || part.is_empty())
        || request.workflow_ref.trim().is_empty()
    {
        return Err(ApiError::BadRequest("invalid automation settings".into()));
    }
    let approval_scope = request
        .approval_scope
        .map(|scope| DiscordApprovalScopeRecord {
            connection: scope.connection,
            guild_id: scope.guild_id,
            channel_id: scope.channel_id,
            thread_id: scope.thread_id.filter(|value| !value.is_empty()),
        });
    if let Some(scope) = &approval_scope
        && !state
            .repository
            .discord_approval_scope_is_ready(scope)
            .await?
    {
        return Err(ApiError::BadRequest(
            "Discord approval destination is not ready or allowlisted".into(),
        ));
    }
    let github = state.github_setup.local_settings().await?;
    if !github.repositories.contains(&request.target_repository) {
        return Err(ApiError::BadRequest(
            "target repository must already be selected for publication".into(),
        ));
    }
    let workflow_source = state.github_workflow_source_setup.local_settings().await?;
    if !workflow_source
        .repositories
        .contains(&request.workflow_repository)
    {
        return Err(ApiError::BadRequest(
            "workflow repository must already be selected for read-only source access".into(),
        ));
    }
    state
        .repository
        .save_automation_settings(&AutomationSettingsRecord {
            target_repository: request.target_repository,
            workflow_repository: request.workflow_repository,
            workflow_path: request.workflow_path,
            workflow_ref: request.workflow_ref,
            approval_scope,
        })
        .await?;
    automation_settings(State(state)).await
}

async fn openclaw_a2a_settings(State(state): State<ApiState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(serde_json::to_value(
        state.openclaw_a2a.settings().await?,
    )?))
}

#[derive(Debug, Deserialize)]
struct ConfigureOpenClawA2aRequest {
    endpoint: String,
    agent_id: String,
    token: String,
}

async fn configure_openclaw_a2a(
    State(state): State<ApiState>,
    Json(request): Json<ConfigureOpenClawA2aRequest>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(serde_json::to_value(
        state
            .openclaw_a2a
            .configure(request.endpoint, request.agent_id, request.token)
            .await?,
    )?))
}

async fn disconnect_openclaw_a2a(State(state): State<ApiState>) -> Result<Json<Value>, ApiError> {
    state.openclaw_a2a.disconnect().await?;
    openclaw_a2a_settings(State(state)).await
}

async fn model_provider_settings(State(state): State<ApiState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(serde_json::to_value(
        state.model_providers.settings().await?,
    )?))
}

#[derive(Debug, Deserialize)]
struct ConfigureOpenAiRequest {
    api_key: String,
}

async fn configure_openai(
    State(state): State<ApiState>,
    Json(request): Json<ConfigureOpenAiRequest>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(serde_json::to_value(
        state
            .model_providers
            .configure_openai(request.api_key)
            .await?,
    )?))
}

#[derive(Debug, Deserialize)]
struct SelectOpenAiModelRequest {
    model: String,
}

async fn set_openai_model(
    State(state): State<ApiState>,
    Json(request): Json<SelectOpenAiModelRequest>,
) -> Result<Json<Value>, ApiError> {
    state.model_providers.set_model(&request.model).await?;
    model_provider_settings(State(state)).await
}

async fn disconnect_openai(State(state): State<ApiState>) -> Result<Json<Value>, ApiError> {
    state.model_providers.disconnect().await?;
    model_provider_settings(State(state)).await
}

async fn github_settings(State(state): State<ApiState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(serde_json::to_value(
        state.github_setup.settings().await?,
    )?))
}

async fn start_github_setup(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let host = headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| ApiError::BadRequest("Host header is required".into()))?;
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("http");
    let start = state
        .github_setup
        .begin(&format!("{scheme}://{host}"))
        .await?;
    Ok(Json(serde_json::to_value(start)?))
}

#[derive(Debug, Deserialize)]
struct GithubManifestCallback {
    state: String,
    code: String,
}

async fn complete_github_manifest(
    State(state): State<ApiState>,
    Query(callback): Query<GithubManifestCallback>,
) -> Result<Redirect, ApiError> {
    let completion = state
        .github_setup
        .complete_manifest(&callback.state, &callback.code)
        .await?;
    Ok(Redirect::temporary(&completion.install_url))
}

#[derive(Debug, Deserialize)]
struct GithubInstallationCallback {
    installation_id: u64,
}

async fn complete_github_installation(
    State(state): State<ApiState>,
    Query(callback): Query<GithubInstallationCallback>,
) -> Result<Redirect, ApiError> {
    state
        .github_setup
        .verify_installation(callback.installation_id)
        .await?;
    Ok(Redirect::temporary("/#github-settings"))
}

#[derive(Debug, Deserialize)]
struct GithubRepositoriesRequest {
    repositories: Vec<String>,
}

async fn set_github_repositories(
    State(state): State<ApiState>,
    Json(request): Json<GithubRepositoriesRequest>,
) -> Result<Json<Value>, ApiError> {
    state
        .github_setup
        .set_repositories(request.repositories)
        .await?;
    github_settings(State(state)).await
}

async fn disconnect_github(State(state): State<ApiState>) -> Result<Json<Value>, ApiError> {
    let uninstall_url = state.github_setup.disconnect().await?;
    Ok(Json(json!({
        "status": "not_configured",
        "uninstall_url": uninstall_url
    })))
}

async fn github_workflow_source_settings(
    State(state): State<ApiState>,
) -> Result<Json<Value>, ApiError> {
    let mut settings = state.github_workflow_source_setup.local_settings().await?;
    if !state
        .github_workflow_source_setup
        .selected_secret_is_valid()
        .await?
    {
        settings.status = "invalid";
    } else if settings.installation_id.is_some() {
        match state.github_workflow_source_setup.settings().await {
            Ok(remote) => settings = remote,
            Err(_) => settings.status = "invalid",
        }
    }
    if settings.status == "ready"
        && state
            .github_workflow_source_credentials
            .health()
            .await
            .is_err()
    {
        settings.status = "invalid";
    }
    Ok(Json(serde_json::to_value(settings)?))
}

async fn start_github_workflow_source_setup(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let host = headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| ApiError::BadRequest("Host header is required".into()))?;
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("http");
    let start = state
        .github_workflow_source_setup
        .begin(&format!("{scheme}://{host}"))
        .await?;
    Ok(Json(serde_json::to_value(start)?))
}

async fn complete_github_workflow_source_manifest(
    State(state): State<ApiState>,
    Query(callback): Query<GithubManifestCallback>,
) -> Result<Redirect, ApiError> {
    let completion = state
        .github_workflow_source_setup
        .complete_manifest(&callback.state, &callback.code)
        .await?;
    Ok(Redirect::temporary(&completion.install_url))
}

async fn complete_github_workflow_source_installation(
    State(state): State<ApiState>,
    Query(callback): Query<GithubInstallationCallback>,
) -> Result<Redirect, ApiError> {
    state
        .github_workflow_source_setup
        .verify_installation(callback.installation_id)
        .await?;
    Ok(Redirect::temporary("/#github-workflow-source-settings"))
}

async fn set_github_workflow_source_repositories(
    State(state): State<ApiState>,
    Json(request): Json<GithubRepositoriesRequest>,
) -> Result<Json<Value>, ApiError> {
    state
        .github_workflow_source_setup
        .set_repositories(request.repositories)
        .await?;
    github_workflow_source_settings(State(state)).await
}

async fn disconnect_github_workflow_source(
    State(state): State<ApiState>,
) -> Result<Json<Value>, ApiError> {
    let uninstall_url = state.github_workflow_source_setup.disconnect().await?;
    Ok(Json(json!({
        "status": "not_configured",
        "uninstall_url": uninstall_url
    })))
}

async fn start_github_merge_setup(
    State(state): State<ApiState>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let host = headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| ApiError::BadRequest("Host header is required".into()))?;
    let scheme = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("http");
    Ok(Json(serde_json::to_value(
        state
            .github_merge_setup
            .begin(&format!("{scheme}://{host}"))
            .await?,
    )?))
}

async fn complete_github_merge_manifest(
    State(state): State<ApiState>,
    Query(callback): Query<GithubManifestCallback>,
) -> Result<Redirect, ApiError> {
    let completion = state
        .github_merge_setup
        .complete_manifest(&callback.state, &callback.code)
        .await?;
    Ok(Redirect::temporary(&completion.install_url))
}

async fn complete_github_merge_installation(
    State(state): State<ApiState>,
    Query(callback): Query<GithubInstallationCallback>,
) -> Result<Redirect, ApiError> {
    state
        .github_merge_setup
        .verify_installation(callback.installation_id)
        .await?;
    Ok(Redirect::temporary("/#github-merge-settings"))
}

async fn set_github_merge_repositories(
    State(state): State<ApiState>,
    Json(request): Json<GithubRepositoriesRequest>,
) -> Result<Json<Value>, ApiError> {
    state
        .github_merge_setup
        .set_repositories(request.repositories)
        .await?;
    github_merge_settings(State(state)).await
}

async fn github_merge_settings(State(state): State<ApiState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(serde_json::to_value(
        state.github_merge_setup.settings().await?,
    )?))
}

async fn configure_github_merge(
    State(state): State<ApiState>,
    Json(request): Json<GithubMergeConfigure>,
) -> Result<Json<Value>, ApiError> {
    state.github_merge_setup.configure(request).await?;
    github_merge_settings(State(state)).await
}

async fn disconnect_github_merge(State(state): State<ApiState>) -> Result<Json<Value>, ApiError> {
    state.github_merge_setup.disconnect().await?;
    github_merge_settings(State(state)).await
}

#[derive(Debug, Deserialize)]
struct CreateRunRequest {
    blueprint: Blueprint,
    source_commit: String,
    input: Value,
}

#[derive(Debug, Serialize)]
struct CreateRunResponse {
    run_id: RunId,
    status: Value,
}

async fn create_run(
    State(state): State<ApiState>,
    Json(request): Json<CreateRunRequest>,
) -> Result<(StatusCode, Json<CreateRunResponse>), ApiError> {
    request.blueprint.validate()?;
    if !is_commit_identifier(&request.source_commit) {
        return Err(ApiError::BadRequest(
            "source_commit must be a 7-64 character hexadecimal commit identifier".into(),
        ));
    }

    let blueprint_id = BlueprintVersionId::new();
    let run_id = RunId::new();
    let blueprint_value = serde_json::to_value(&request.blueprint)?;
    state
        .repository
        .insert_blueprint_version(&NewBlueprintVersion {
            id: blueprint_id,
            name: request.blueprint.name.clone(),
            version: request.source_commit,
            content_sha256: digest_json(&blueprint_value),
            definition: blueprint_value,
        })
        .await?;
    state
        .repository
        .create_run(&NewRun {
            id: run_id,
            blueprint_version_id: blueprint_id,
            input_sha256: digest_json(&request.input),
            input: request.input,
        })
        .await?;

    let outcome = FixtureScheduler::new(state.repository.clone())
        .advance(run_id, &request.blueprint, false)
        .await?;

    let status = match outcome {
        autofactum_runtime::SchedulerOutcome::AwaitingApproval { node_id } => {
            json!({"state": "awaiting_approval", "node_id": node_id})
        }
        autofactum_runtime::SchedulerOutcome::Complete => json!({"state": "complete"}),
    };

    Ok((
        StatusCode::CREATED,
        Json(CreateRunResponse { run_id, status }),
    ))
}

async fn list_runs(State(state): State<ApiState>) -> Result<Json<Value>, ApiError> {
    let runs = state.repository.list_runs(50).await?;
    Ok(Json(json!({
        "runs": runs.into_iter().map(|run| json!({
            "id": run.id,
            "status": run.status,
            "revision": run.revision,
            "blueprint_version_id": run.blueprint_version_id,
        })).collect::<Vec<_>>()
    })))
}

async fn get_run(
    State(state): State<ApiState>,
    Path(run_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    run_details(&state, parse_run_id(&run_id)?).await
}

async fn run_details(state: &ApiState, run_id: RunId) -> Result<Json<Value>, ApiError> {
    let run = state.repository.load_run(run_id).await?;
    let blueprint = state
        .repository
        .load_blueprint_version(run.blueprint_version_id)
        .await?;
    let protected = certificate_review_required(&blueprint.definition);
    let publisher = blueprint.definition["workflow"]["spec"]["nodes"]
        .as_array()
        .and_then(|nodes| {
            nodes
                .iter()
                .find(|node| node["machine"] == "github.pull-request")
        })
        .and_then(|node| node["id"].as_str());
    let events = state.repository.load_events(run_id).await?;
    let nodes = state.repository.load_node_executions(run_id).await?;

    Ok(Json(json!({
        "id": run.id,
        "blueprint_version_id": run.blueprint_version_id,
        "status": run.status,
        "revision": run.revision,
        "input": if protected { Value::Null } else { run.input },
        "events": events.into_iter().map(|event| json!({
            "sequence": event.sequence,
            "kind": event.kind,
            "payload": if protected && event.kind != "approval.requested" { Value::Null } else { event.payload },
        })).collect::<Vec<_>>(),
        "nodes": nodes.into_iter().map(|node| json!({
            "id": node.node_id,
            "status": node.status.as_str(),
            "attempt": node.attempt,
            "output": if !protected || publisher == Some(&node.node_id) { node.output } else { None },
        })).collect::<Vec<_>>(),
    })))
}

async fn list_approvals(State(state): State<ApiState>) -> Result<Json<Value>, ApiError> {
    let approvals = state.repository.list_pending_approvals().await?;
    let pull_request_gates = state
        .repository
        .list_waiting_pull_request_approval_gates()
        .await?;
    let discord_human_gates = sqlx::query(
        "SELECT g.run_id, g.node_id, g.status, g.policy_version,
                encode(g.subject_sha256, 'hex') AS subject_sha256,
                encode(g.action_sha256, 'hex') AS action_sha256,
                g.repository, g.pull_request_number, g.expected_head_sha,
                g.last_mismatch_reason, d.provider_message_id,
                w.status AS watch_status, w.last_outcome,
                a.decision, a.decided_at::text AS decided_at,
                a.human_identity_id, a.provider_subject,
                a.source_connection_id, a.source_tenant_id,
                a.provider_interaction_id
         FROM human_approval_gates g
         LEFT JOIN provider_deliveries d ON d.id = g.delivery_id
         LEFT JOIN discord_reaction_watches w ON w.id = g.reaction_watch_id
         LEFT JOIN approval_attestations a
           ON a.run_id = g.run_id AND a.node_id = g.node_id
         WHERE g.discord_connection_id IS NOT NULL
         ORDER BY g.created_at DESC, g.run_id, g.node_id LIMIT 50",
    )
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .map(|row| -> Result<Value, sqlx::Error> {
        Ok(json!({
            "run_id": row.try_get::<Uuid, _>("run_id")?,
            "node_id": row.try_get::<String, _>("node_id")?,
            "status": row.try_get::<String, _>("status")?,
            "policy_version": row.try_get::<String, _>("policy_version")?,
            "subject_sha256": row.try_get::<String, _>("subject_sha256")?,
            "action_sha256": row.try_get::<Option<String>, _>("action_sha256")?,
            "repository": row.try_get::<Option<String>, _>("repository")?,
            "pull_request_number": row.try_get::<Option<i64>, _>("pull_request_number")?,
            "expected_head_sha": row.try_get::<Option<String>, _>("expected_head_sha")?,
            "last_mismatch_reason": row.try_get::<Option<String>, _>("last_mismatch_reason")?,
            "provider_message_id": row.try_get::<Option<String>, _>("provider_message_id")?,
            "watch_status": row.try_get::<Option<String>, _>("watch_status")?,
            "watch_outcome": row.try_get::<Option<String>, _>("last_outcome")?,
            "decision": row.try_get::<Option<String>, _>("decision")?,
            "decided_at": row.try_get::<Option<String>, _>("decided_at")?,
            "human_identity_id": row.try_get::<Option<Uuid>, _>("human_identity_id")?,
            "provider_subject": row.try_get::<Option<String>, _>("provider_subject")?,
            "source_connection_id": row.try_get::<Option<String>, _>("source_connection_id")?,
            "source_tenant_id": row.try_get::<Option<String>, _>("source_tenant_id")?,
            "provider_interaction_id": row.try_get::<Option<String>, _>("provider_interaction_id")?,
        }))
    })
    .collect::<Result<Vec<_>, _>>()?;
    let github_merges = sqlx::query(
        "SELECT m.run_id, m.node_id, m.status, m.repository,
                m.pull_request_number, m.expected_head_sha, m.observed_head_sha,
                m.approval_attestation_id, m.merge_identity_subject,
                m.mismatch_reason, m.failure_reason, m.provider_request_id,
                m.provider_receipt, m.merge_sha,
                m.created_at::text AS created_at,
                m.submitted_at::text AS submitted_at,
                m.reconciled_at::text AS reconciled_at,
                m.completed_at::text AS completed_at,
                a.human_identity_id, a.source_adapter, a.provider_subject,
                a.decision, a.decided_at::text AS decided_at
         FROM github_merge_executions m
         JOIN approval_attestations a ON a.id = m.approval_attestation_id
         ORDER BY m.created_at DESC, m.run_id, m.node_id LIMIT 50",
    )
    .fetch_all(&state.pool)
    .await?
    .into_iter()
    .map(|row| -> Result<Value, sqlx::Error> {
        Ok(json!({
            "run_id": row.try_get::<Uuid, _>("run_id")?,
            "node_id": row.try_get::<String, _>("node_id")?,
            "status": row.try_get::<String, _>("status")?,
            "repository": row.try_get::<String, _>("repository")?,
            "pull_request_number": row.try_get::<i64, _>("pull_request_number")?,
            "expected_head_sha": row.try_get::<String, _>("expected_head_sha")?,
            "observed_head_sha": row.try_get::<Option<String>, _>("observed_head_sha")?,
            "approval_attestation_id": row.try_get::<Uuid, _>("approval_attestation_id")?,
            "merge_identity_subject": row.try_get::<Option<String>, _>("merge_identity_subject")?,
            "mismatch_reason": row.try_get::<Option<String>, _>("mismatch_reason")?,
            "failure_reason": row.try_get::<Option<String>, _>("failure_reason")?,
            "provider_request_id": row.try_get::<Option<String>, _>("provider_request_id")?,
            "provider_receipt": row.try_get::<Option<String>, _>("provider_receipt")?,
            "merge_sha": row.try_get::<Option<String>, _>("merge_sha")?,
            "created_at": row.try_get::<String, _>("created_at")?,
            "submitted_at": row.try_get::<Option<String>, _>("submitted_at")?,
            "reconciled_at": row.try_get::<Option<String>, _>("reconciled_at")?,
            "completed_at": row.try_get::<Option<String>, _>("completed_at")?,
            "human_identity_id": row.try_get::<Uuid, _>("human_identity_id")?,
            "approval_provider": row.try_get::<String, _>("source_adapter")?,
            "approval_provider_subject": row.try_get::<String, _>("provider_subject")?,
            "approval_decision": row.try_get::<String, _>("decision")?,
            "approval_decided_at": row.try_get::<String, _>("decided_at")?,
        }))
    })
    .collect::<Result<Vec<_>, _>>()?;
    Ok(Json(json!({
        "approvals": approvals.into_iter().map(|approval| json!({
            "run_id": approval.run_id,
            "node_id": approval.node_id,
            "policy": approval.policy,
            "action_sha256": hex_digest(&approval.action_sha256),
        })).collect::<Vec<_>>(),
        "discord_human_gates": discord_human_gates,
        "github_merges": github_merges,
        "pull_request_gates": pull_request_gates.into_iter().map(|gate| json!({
            "run_id": gate.run_id,
            "node_id": gate.node_id,
            "policy": "github.pull-request-review",
            "repository": gate.repository,
            "pull_request_number": gate.pull_request_number,
            "pull_request_url": gate.pull_request_url,
            "expected_head_sha": gate.expected_head_sha,
            "required_approvals": gate.required_approvals,
            "require_status_checks": gate.require_status_checks,
            "allow_draft": gate.allow_draft,
            "observation": gate.last_observation,
        })).collect::<Vec<_>>()
    })))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ApprovalDecision {
    Approve,
    Reject,
}

#[derive(Debug, Deserialize)]
struct ApprovalRequest {
    decision: ApprovalDecision,
    action_sha256: String,
    decided_by: String,
}

fn certificate_review_required(definition: &Value) -> bool {
    definition["workflow"]["metadata"]["annotations"]
        .get("autofactum.dev/docker-review-test")
        .is_some()
}

async fn decide_approval(
    State(state): State<ApiState>,
    Path((run_id, node_id)): Path<(String, String)>,
    Json(request): Json<ApprovalRequest>,
) -> Result<Json<Value>, ApiError> {
    let run_id = parse_run_id(&run_id)?;
    let run = state.repository.load_run(run_id).await?;
    let blueprint = state
        .repository
        .load_blueprint_version(run.blueprint_version_id)
        .await?;
    if certificate_review_required(&blueprint.definition) {
        return Err(StoreError::ApprovalMismatch.into());
    }
    let digest = parse_digest(&request.action_sha256)?;

    match request.decision {
        ApprovalDecision::Approve => {
            let run = state
                .repository
                .approve_node(run_id, &node_id, &digest, &request.decided_by)
                .await?;
            let stored = state
                .repository
                .load_blueprint_version(run.blueprint_version_id)
                .await?;
            if let Ok(blueprint) = serde_json::from_value::<Blueprint>(stored.definition) {
                FixtureScheduler::new(state.repository.clone())
                    .advance(run_id, &blueprint, false)
                    .await?;
            }
        }
        ApprovalDecision::Reject => {
            state
                .repository
                .reject_node(run_id, &node_id, &digest, &request.decided_by)
                .await?;
        }
    }

    run_details(&state, run_id).await
}

#[derive(Debug, thiserror::Error)]
enum ApiError {
    #[error("{0}")]
    BadRequest(String),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Scheduler(#[from] SchedulerError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error(transparent)]
    GithubSetup(#[from] GithubSetupError),
    #[error(transparent)]
    GithubOutput(#[from] GithubOutputError),
    #[error(transparent)]
    GithubMergeSetup(#[from] GithubMergeSetupError),
    #[error(transparent)]
    ModelProvider(#[from] ModelProviderError),
    #[error(transparent)]
    OpenClawA2a(#[from] OpenClawA2aError),
    #[error(transparent)]
    Discord(#[from] discord::DiscordApiError),
}

impl From<autofactum_workflow_schema::ValidationError> for ApiError {
    fn from(error: autofactum_workflow_schema::ValidationError) -> Self {
        Self::BadRequest(error.to_string())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::BadRequest(_) | Self::Json(_) => StatusCode::BAD_REQUEST,
            Self::Store(StoreError::RunNotFound(_)) => StatusCode::NOT_FOUND,
            Self::Store(StoreError::ApprovalMismatch) => StatusCode::CONFLICT,
            Self::GithubSetup(
                GithubSetupError::InvalidOrigin
                | GithubSetupError::InvalidSetupState
                | GithubSetupError::RepositorySelectionRequired
                | GithubSetupError::RepositoryNotInstalled,
            ) => StatusCode::BAD_REQUEST,
            Self::GithubSetup(GithubSetupError::NotConfigured) => StatusCode::NOT_FOUND,
            Self::GithubSetup(GithubSetupError::InstallationRequired) => StatusCode::CONFLICT,
            Self::GithubSetup(_) | Self::GithubOutput(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::GithubMergeSetup(
                GithubMergeSetupError::InvalidConfiguration
                | GithubMergeSetupError::InvalidOrigin
                | GithubMergeSetupError::InvalidSetupState
                | GithubMergeSetupError::RepositorySelectionRequired
                | GithubMergeSetupError::RepositoryNotInstalled,
            ) => StatusCode::BAD_REQUEST,
            Self::GithubMergeSetup(GithubMergeSetupError::NotConfigured) => StatusCode::NOT_FOUND,
            Self::GithubMergeSetup(GithubMergeSetupError::InstallationRequired) => {
                StatusCode::CONFLICT
            }
            Self::GithubMergeSetup(
                GithubMergeSetupError::VerificationRejected(_)
                | GithubMergeSetupError::IdentityConflict
                | GithubMergeSetupError::PermissionMismatch,
            ) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::GithubMergeSetup(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::ModelProvider(
                ModelProviderError::EmptyCredential | ModelProviderError::ModelUnavailable,
            ) => StatusCode::BAD_REQUEST,
            Self::ModelProvider(ModelProviderError::NotConfigured) => StatusCode::NOT_FOUND,
            Self::ModelProvider(ModelProviderError::VerificationRejected(_)) => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            Self::ModelProvider(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::OpenClawA2a(
                OpenClawA2aError::EmptyCredential
                | OpenClawA2aError::InvalidRequest
                | OpenClawA2aError::InvalidEndpoint,
            ) => StatusCode::BAD_REQUEST,
            Self::OpenClawA2a(OpenClawA2aError::NotConfigured) => StatusCode::NOT_FOUND,
            Self::OpenClawA2a(OpenClawA2aError::AuthenticationRejected) => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            Self::OpenClawA2a(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Store(_) | Self::Scheduler(_) | Self::Database(_) | Self::Discord(_) => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        };
        (status, Json(json!({"error": self.to_string()}))).into_response()
    }
}

fn parse_run_id(value: &str) -> Result<RunId, ApiError> {
    Uuid::from_str(value)
        .map(RunId::from_uuid)
        .map_err(|_| ApiError::BadRequest("invalid run id".into()))
}

fn digest_json(value: &Value) -> [u8; 32] {
    Sha256::digest(serde_json::to_vec(value).expect("JSON serialization is infallible")).into()
}

fn parse_digest(value: &str) -> Result<[u8; 32], ApiError> {
    if value.len() != 64 {
        return Err(ApiError::BadRequest(
            "action_sha256 must contain 64 hexadecimal characters".into(),
        ));
    }

    let mut digest = [0_u8; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)
            .map_err(|_| ApiError::BadRequest("action_sha256 must be hexadecimal".into()))?;
    }
    Ok(digest)
}

fn hex_digest(digest: &[u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn is_commit_identifier(value: &str) -> bool {
    (7..=64).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use autofactum_storage::{
        AutomationSettingsRecord, DiscordApprovalScopeRecord,
        GithubWorkflowSourceAppConnectionRecord, PgRunRepository,
    };
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use sqlx::PgPool;
    use tower::ServiceExt;

    use super::{ApiState, automation_credential_coverage, router};

    fn create_request() -> Value {
        json!({
            "source_commit": "abcdef1234567890",
            "input": {"proposal": "add the run API"},
            "blueprint": serde_json::from_str::<Value>(
                include_str!("../../../examples/investigation-to-spec.json")
            ).unwrap()
        })
    }

    async fn response_json(response: axum::response::Response) -> Value {
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        serde_json::from_slice(&bytes).unwrap()
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn automation_coverage_rejects_uncovered_repositories(pool: PgPool) {
        let repository = PgRunRepository::new(pool.clone());
        let settings = AutomationSettingsRecord {
            target_repository: "example/target".into(),
            workflow_repository: "example/workflows".into(),
            workflow_path: "workflow.yaml".into(),
            workflow_ref: "main".into(),
            approval_scope: None,
        };
        repository
            .save_github_app_connection(10, "target", &[1; 32])
            .await
            .unwrap();
        repository.set_github_installation(11).await.unwrap();
        repository
            .set_github_repositories(std::slice::from_ref(&settings.target_repository))
            .await
            .unwrap();
        let mut source = GithubWorkflowSourceAppConnectionRecord {
            app_id: 20,
            app_slug: "source".into(),
            installation_id: Some(21),
            repositories: vec!["example/other".into()],
            pem_sha256: [2; 32],
        };
        repository
            .save_github_workflow_source_app_connection(&source)
            .await
            .unwrap();

        let (status, coverage) = automation_credential_coverage(&repository, &settings)
            .await
            .unwrap()
            .status(&settings, true, true);
        assert_eq!(status, "not_ready");
        assert_eq!(coverage["workflow_source"]["status"], "not_ready");
        assert_eq!(coverage["target_publication"]["status"], "ready");
        assert_eq!(coverage["separated"], true);

        source.repositories = vec![settings.workflow_repository.clone()];
        repository
            .save_github_workflow_source_app_connection(&source)
            .await
            .unwrap();
        let (status, coverage) = automation_credential_coverage(&repository, &settings)
            .await
            .unwrap()
            .status(&settings, true, true);
        assert_eq!(status, "ready");
        assert_eq!(coverage["workflow_source"]["status"], "ready");

        let app = router(ApiState::new(pool));
        let rejected = app
            .clone()
            .oneshot(
                Request::put("/v1/automation/settings")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "target_repository": "example/new-target",
                            "workflow_repository": "example/unselected-workflows",
                            "workflow_path": "workflow.yaml",
                            "workflow_ref": "main"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rejected.status(), StatusCode::BAD_REQUEST);
        let target = repository
            .load_github_app_connection()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            target.repositories,
            vec![settings.target_repository.clone()]
        );
        let persisted_source = repository
            .load_github_workflow_source_app_connection()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            persisted_source.repositories,
            vec![settings.workflow_repository.clone()]
        );

        let source_response = app
            .clone()
            .oneshot(
                Request::get("/v1/github/workflow-source/settings")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(source_response.status(), StatusCode::OK);
        let source_response = response_json(source_response).await;
        assert_eq!(source_response["status"], "invalid");
        assert!(!source_response.to_string().contains("pem"));

        source.installation_id = None;
        repository
            .save_github_workflow_source_app_connection(&source)
            .await
            .unwrap();
        let preinstallation_restore = app
            .clone()
            .oneshot(
                Request::get("/v1/github/workflow-source/settings")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(preinstallation_restore.status(), StatusCode::OK);
        assert_eq!(
            response_json(preinstallation_restore).await["status"],
            "invalid"
        );

        repository
            .save_automation_settings(&settings)
            .await
            .unwrap();
        let response = app
            .oneshot(
                Request::get("/v1/automation/settings")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let response = response_json(response).await;
        assert_eq!(response["status"], "not_ready");
        assert_eq!(
            response["credential_roles"]["workflow_source"]["status"],
            "not_ready"
        );
        assert_eq!(
            response["credential_roles"]["target_publication"]["status"],
            "not_ready"
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn automation_endpoints_report_each_credential_role_independently(pool: PgPool) {
        use super::{
            GithubSetupService, GithubWorkflowSourceSetupService, StoredGithubCredentialProvider,
            StoredGithubWorkflowSourceCredentialProvider,
        };
        use axum::{
            Json, Router,
            routing::{get, post},
        };
        use rsa::{
            RsaPrivateKey,
            pkcs8::{EncodePrivateKey, LineEnding},
        };
        use sha2::{Digest, Sha256};

        let repository = PgRunRepository::new(pool.clone());
        let settings = AutomationSettingsRecord {
            target_repository: "example/target".into(),
            workflow_repository: "example/workflows".into(),
            workflow_path: "workflow.yaml".into(),
            workflow_ref: "main".into(),
            approval_scope: None,
        };
        repository
            .save_automation_settings(&settings)
            .await
            .unwrap();

        // Ephemeral fixture keys; every credential request goes to loopback.
        let directory = tempfile::tempdir().unwrap();
        let target_path = directory.path().join("target.pem");
        let source_path = directory.path().join("source.pem");
        let fixture_key = || {
            RsaPrivateKey::new(&mut rand::thread_rng(), 2048)
                .unwrap()
                .to_pkcs8_pem(LineEnding::LF)
                .unwrap()
        };
        let target_key = fixture_key();
        let source_key = fixture_key();
        let target_digest: [u8; 32] = Sha256::digest(target_key.as_bytes()).into();
        let source_digest: [u8; 32] = Sha256::digest(source_key.as_bytes()).into();
        std::fs::write(&target_path, target_key.as_bytes()).unwrap();
        for (key, digest) in [(&source_key, source_digest), (&target_key, target_digest)] {
            std::fs::write(
                directory
                    .path()
                    .join(format!("source.pem.{}", super::hex_digest(&digest))),
                key.as_bytes(),
            )
            .unwrap();
        }

        repository
            .save_github_app_connection(10, "target", &target_digest)
            .await
            .unwrap();
        repository.set_github_installation(11).await.unwrap();

        for (
            case,
            source_covers,
            target_covers,
            source_healthy,
            target_healthy,
            first_target_healthy,
            app_collision,
            key_collision,
        ) in [
            ("healthy", true, true, true, true, None, false, false),
            (
                "source uncovered",
                false,
                true,
                true,
                true,
                None,
                false,
                false,
            ),
            (
                "target uncovered",
                true,
                false,
                true,
                true,
                None,
                false,
                false,
            ),
            (
                "source unhealthy",
                true,
                true,
                false,
                true,
                None,
                false,
                false,
            ),
            (
                "target unhealthy",
                true,
                true,
                true,
                false,
                None,
                false,
                false,
            ),
            (
                "first target healthy, configured target unhealthy",
                true,
                true,
                true,
                false,
                Some(true),
                false,
                false,
            ),
            (
                "first target unhealthy, configured target healthy",
                true,
                true,
                true,
                true,
                Some(false),
                false,
                false,
            ),
            ("shared App", true, true, true, true, None, true, false),
            (
                "shared key digest",
                true,
                true,
                true,
                true,
                None,
                false,
                true,
            ),
        ] {
            let source_app_id = if app_collision { 10 } else { 20 };
            let source = GithubWorkflowSourceAppConnectionRecord {
                app_id: source_app_id,
                app_slug: "source".into(),
                installation_id: Some(21),
                repositories: vec![if source_covers {
                    settings.workflow_repository.clone()
                } else {
                    "example/other".into()
                }],
                pem_sha256: if key_collision {
                    target_digest
                } else {
                    source_digest
                },
            };
            let mut target_repositories = vec![if target_covers {
                settings.target_repository.clone()
            } else {
                "example/other".into()
            }];
            if first_target_healthy.is_some() {
                // Sorts before example/target regardless of persisted order.
                target_repositories.push("example/aaa".into());
            }
            repository
                .set_github_repositories(&target_repositories)
                .await
                .unwrap();
            if app_collision {
                // Simulate inconsistent restored data in this test database only.
                sqlx::query("ALTER TABLE github_workflow_source_app_connections DISABLE TRIGGER github_workflow_source_role_separation")
                    .execute(&pool).await.unwrap();
            }
            repository
                .save_github_workflow_source_app_connection(&source)
                .await
                .unwrap();

            let read_permissions = || json!({"contents":"read","metadata":"read"});
            let token_response = |healthy, permissions| {
                if healthy {
                    (
                        StatusCode::CREATED,
                        Json(json!({
                            "token": "loopback-fixture-token",
                            "expires_at": "2099-01-01T00:00:00Z",
                            "permissions": permissions,
                        })),
                    )
                } else {
                    (StatusCode::FORBIDDEN, Json(json!({})))
                }
            };
            let fixture = Router::new()
                .route("/app/installations/21", get(move || async move {
                    Json(json!({"id":21,"app_id":source_app_id,"permissions":read_permissions()}))
                }))
                .route("/app/installations/21/access_tokens", post(move || async move {
                    token_response(source_healthy, read_permissions())
                }))
                .route("/app/installations/11/access_tokens", post(move |Json(body): Json<Value>| async move {
                    let healthy = match body["repositories"] {
                        ref repositories if *repositories == json!(["aaa"]) => {
                            first_target_healthy.expect("unexpected first target probe")
                        }
                        ref repositories if *repositories == json!(["target"]) && target_covers => target_healthy,
                        _ => panic!("unexpected target repository selection"),
                    };
                    token_response(healthy, json!({
                        "contents":"write","issues":"write","metadata":"read","pull_requests":"write"
                    }))
                }));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base_url = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move { axum::serve(listener, fixture).await.unwrap() });
            for endpoint in ["/ready", "/v1/automation/settings"] {
                let app = router(
                    ApiState::new(pool.clone())
                        .with_github_services(
                            GithubSetupService::new(repository.clone(), target_path.clone())
                                .unwrap(),
                            StoredGithubCredentialProvider::new(
                                repository.clone(),
                                target_path.clone(),
                            )
                            .with_api_base_url(base_url.clone()),
                        )
                        .with_github_workflow_source_services(
                            GithubWorkflowSourceSetupService::new(
                                repository.clone(),
                                source_path.clone(),
                            )
                            .unwrap(),
                            StoredGithubWorkflowSourceCredentialProvider::new(
                                repository.clone(),
                                source_path.clone(),
                            )
                            .with_api_base_url(base_url.clone()),
                        ),
                );
                let response = app
                    .oneshot(Request::get(endpoint).body(Body::empty()).unwrap())
                    .await
                    .unwrap();
                assert_eq!(response.status(), StatusCode::OK, "{case}: {endpoint}");
                let body = response_json(response).await;
                let automation = if endpoint == "/ready" {
                    assert_eq!(body["status"], "ready", "{case}");
                    assert_eq!(body["process_status"], "ready", "{case}");
                    assert_eq!(
                        body["github_workflow_source"]["status"],
                        if source_healthy { "ready" } else { "invalid" },
                        "{case}"
                    );
                    assert_eq!(
                        body["github"]["status"],
                        if target_covers && target_healthy {
                            "ready"
                        } else {
                            "invalid"
                        },
                        "{case}"
                    );
                    &body["automation"]
                } else {
                    &body
                };
                let role_status = |ready| if ready { "ready" } else { "not_ready" };
                assert_eq!(
                    automation["status"],
                    if source_covers
                        && target_covers
                        && source_healthy
                        && target_healthy
                        && !app_collision
                        && !key_collision
                    {
                        "ready"
                    } else {
                        "not_ready"
                    },
                    "{case}: {endpoint}"
                );
                assert_eq!(
                    automation["credential_roles"],
                    json!({
                        "workflow_source": {
                            "status": role_status(source_covers && source_healthy),
                            "repository": settings.workflow_repository,
                        },
                        "target_publication": {
                            "status": role_status(target_covers && target_healthy),
                            "repository": settings.target_repository,
                        },
                        "separated": !app_collision && !key_collision,
                    }),
                    "{case}: {endpoint}"
                );
                assert!(
                    !body.to_string().contains("loopback-fixture-token"),
                    "{case}: {endpoint}"
                );
            }
            server.abort();
        }
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn ordinary_run_view_and_decisions_cannot_bypass_private_review(pool: PgPool) {
        let repo = PgRunRepository::new(pool.clone());
        let blueprint = autofactum_domain::BlueprintVersionId::new();
        let run = autofactum_domain::RunId::new();
        let id = run.into_uuid();
        repo.insert_blueprint_version(&autofactum_storage::NewBlueprintVersion {
            id: blueprint,
            name: "protected-review".into(),
            version: "test".into(),
            definition: json!({"workflow": {
                "metadata":{"annotations":{"autofactum.dev/docker-review-test":"v1"}},
                "spec":{"nodes":[{"id":"pr","machine":"github.pull-request"}]}
            }}),
            content_sha256: [1; 32],
        })
        .await
        .unwrap();
        repo.create_run(&autofactum_storage::NewRun {
            id: run,
            blueprint_version_id: blueprint,
            input: json!({"hidden":"PRIVATE-CANDIDATE"}),
            input_sha256: [2; 32],
        })
        .await
        .unwrap();
        sqlx::query("UPDATE workflow_runs SET status='running' WHERE id=$1")
            .bind(id)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO node_executions (run_id,node_id,status,output)
             VALUES ($1,'implement','succeeded',$2), ($1,'pr','pending',NULL)",
        )
        .bind(id)
        .bind(json!({"diff":"PRIVATE-CANDIDATE"}))
        .execute(&pool)
        .await
        .unwrap();
        let digest = [3; 32];
        repo.request_node_approval(run, "pr", "manual", &digest)
            .await
            .unwrap();
        let app = router(ApiState::new(pool));
        let response = app
            .clone()
            .oneshot(
                Request::get(format!("/v1/runs/{id}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let run_info = response_json(response).await;
        assert_eq!(run_info["status"], "awaiting_approval");
        assert!(!run_info.to_string().contains("PRIVATE-CANDIDATE"));
        for decision in ["approve", "reject"] {
            let response = app
                .clone()
                .oneshot(
                    Request::post(format!("/v1/runs/{id}/approvals/pr"))
                        .header("content-type", "application/json")
                        .header("x-canary-principal", "canary-reviewer")
                        .body(Body::from(
                            json!({"decision":decision,
                        "action_sha256":super::hex_digest(&digest),"decided_by":"spoof"})
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::CONFLICT);
        }
        assert!(
            repo.pending_manual_request_id(run, "pr", &digest)
                .await
                .unwrap()
                .is_some()
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn run_lifecycle_is_available_through_http(pool: PgPool) {
        let ui = tempfile::tempdir().unwrap();
        std::fs::create_dir(ui.path().join("assets")).unwrap();
        std::fs::write(
            ui.path().join("index.html"),
            r#"<!doctype html><div id="root">Factory Floor SPA</div><script type="module" src="/assets/index-test.js"></script>"#,
        )
        .unwrap();
        std::fs::write(ui.path().join("assets/index-test.js"), "export {};").unwrap();
        let repository = PgRunRepository::new(pool.clone());
        let app = router(ApiState::new(pool.clone()).with_ui_directory(ui.path().into()));

        for route in ["/", "/discord", "/runs/example"] {
            let response = app
                .clone()
                .oneshot(Request::get(route).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK, "route {route}");
            let body = response.into_body().collect().await.unwrap().to_bytes();
            assert!(
                std::str::from_utf8(&body)
                    .unwrap()
                    .contains("Factory Floor SPA")
            );
        }
        let asset = app
            .clone()
            .oneshot(
                Request::get("/assets/index-test.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(asset.status(), StatusCode::OK);
        let missing_asset = app
            .clone()
            .oneshot(
                Request::get("/assets/missing.js")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(missing_asset.status(), StatusCode::NOT_FOUND);
        let missing_api = app
            .clone()
            .oneshot(Request::get("/v1/not-a-route").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(missing_api.status(), StatusCode::NOT_FOUND);

        let health = app
            .clone()
            .oneshot(Request::get("/health").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(health.status(), StatusCode::OK);

        let ready = app
            .clone()
            .oneshot(Request::get("/ready").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(ready.status(), StatusCode::OK);
        let ready = response_json(ready).await;
        assert_eq!(ready["github"]["status"], "not_configured");
        assert_eq!(ready["model_provider"]["status"], "not_configured");
        assert_eq!(ready["openclaw"]["status"], "not_configured");
        assert_eq!(ready["discord"]["status"], "not_configured");
        assert_eq!(ready["automation"]["status"], "not_configured");

        let automation_settings = app
            .clone()
            .oneshot(
                Request::get("/v1/automation/settings")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(automation_settings.status(), StatusCode::OK);
        assert_eq!(
            response_json(automation_settings).await["status"],
            "not_configured"
        );

        let stale_scope = app
            .clone()
            .oneshot(
                Request::put("/v1/automation/settings")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "target_repository": "example/project",
                            "workflow_repository": "example/workflows",
                            "workflow_path": "workflows/issue-to-pr.yaml",
                            "workflow_ref": "main",
                            "approval_scope": {
                                "connection": "missing",
                                "guild_id": "456",
                                "channel_id": "789"
                            }
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(stale_scope.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response_json(stale_scope).await["error"],
            "Discord approval destination is not ready or allowlisted"
        );

        let factory_id: uuid::Uuid = sqlx::query_scalar("SELECT autofactum_default_factory_id()")
            .fetch_one(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO discord_connection_lifecycle(connection_id, status, factory_id)
             VALUES('production', 'disconnected', $1)",
        )
        .bind(factory_id)
        .execute(&pool)
        .await
        .unwrap();
        let approval_scope = DiscordApprovalScopeRecord {
            connection: "production".into(),
            guild_id: "456".into(),
            channel_id: "789".into(),
            thread_id: None,
        };
        repository
            .save_automation_settings(&AutomationSettingsRecord {
                target_repository: "example/project".into(),
                workflow_repository: "example/workflows".into(),
                workflow_path: "workflows/issue-to-pr.yaml".into(),
                workflow_ref: "main".into(),
                approval_scope: Some(approval_scope.clone()),
            })
            .await
            .unwrap();
        let configured = app
            .clone()
            .oneshot(
                Request::get("/v1/automation/settings")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(configured.status(), StatusCode::OK);
        let configured = response_json(configured).await;
        assert_eq!(configured["approval_scope"]["connection"], "production");
        assert_eq!(configured["approval_scope"]["guild_id"], "456");
        assert_eq!(configured["approval_scope"]["channel_id"], "789");
        assert!(configured["approval_scope"].get("thread_id").is_none());
        assert!(!configured.to_string().contains("token"));

        let openclaw_settings = app
            .clone()
            .oneshot(
                Request::get("/v1/model-providers/openclaw")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(openclaw_settings.status(), StatusCode::OK);
        let openclaw_settings = response_json(openclaw_settings).await;
        assert_eq!(openclaw_settings["status"], "not_configured");

        let invalid_openclaw = app
            .clone()
            .oneshot(
                Request::put("/v1/model-providers/openclaw")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({"endpoint": "invalid", "agent_id": "", "token": ""}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(invalid_openclaw.status(), StatusCode::BAD_REQUEST);

        let model_provider_settings = app
            .clone()
            .oneshot(
                Request::get("/v1/model-providers/openai")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(model_provider_settings.status(), StatusCode::OK);
        let model_provider_settings = response_json(model_provider_settings).await;
        assert_eq!(model_provider_settings["status"], "not_configured");

        let empty_model_provider = app
            .clone()
            .oneshot(
                Request::put("/v1/model-providers/openai")
                    .header("content-type", "application/json")
                    .body(Body::from(json!({"api_key": ""}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(empty_model_provider.status(), StatusCode::BAD_REQUEST);

        let github_settings = app
            .clone()
            .oneshot(
                Request::get("/v1/github/settings")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(github_settings.status(), StatusCode::OK);
        let github_settings = response_json(github_settings).await;
        assert_eq!(github_settings["status"], "not_configured");

        let github_start = app
            .clone()
            .oneshot(
                Request::post("/v1/github/setup/start")
                    .header("host", "factory.local:8081")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(github_start.status(), StatusCode::OK);
        let github_start = response_json(github_start).await;
        assert!(
            github_start["action_url"]
                .as_str()
                .unwrap()
                .starts_with("https://github.com/settings/apps/new?state=")
        );
        assert!(
            github_start["manifest"]
                .as_str()
                .unwrap()
                .contains("http://factory.local:8081/v1/github/setup/callback")
        );

        let workflow_source_settings = app
            .clone()
            .oneshot(
                Request::get("/v1/github/workflow-source/settings")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(workflow_source_settings.status(), StatusCode::OK);
        let workflow_source_settings = response_json(workflow_source_settings).await;
        assert_eq!(workflow_source_settings["status"], "not_configured");
        let sanitized = workflow_source_settings.to_string();
        for forbidden in ["token", "private", "secret", "pem", "path"] {
            assert!(!sanitized.contains(forbidden));
        }

        let workflow_source_start = app
            .clone()
            .oneshot(
                Request::post("/v1/github/workflow-source/setup/start")
                    .header("host", "factory.local:8081")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(workflow_source_start.status(), StatusCode::OK);
        let workflow_source_start = response_json(workflow_source_start).await;
        let workflow_source_manifest: Value =
            serde_json::from_str(workflow_source_start["manifest"].as_str().unwrap()).unwrap();
        assert_eq!(
            workflow_source_manifest["default_permissions"],
            json!({"contents": "read", "metadata": "read"})
        );
        assert_eq!(
            workflow_source_manifest["redirect_url"],
            "http://factory.local:8081/v1/github/workflow-source/setup/callback"
        );

        let created = app
            .clone()
            .oneshot(
                Request::post("/v1/runs")
                    .header("content-type", "application/json")
                    .body(Body::from(create_request().to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(created.status(), StatusCode::CREATED);
        let created = response_json(created).await;
        let run_id = created["run_id"].as_str().unwrap();

        let recent_runs = app
            .clone()
            .oneshot(Request::get("/v1/runs").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(recent_runs.status(), StatusCode::OK);
        let recent_runs = response_json(recent_runs).await;
        assert_eq!(recent_runs["runs"][0]["id"], run_id);

        let approvals = app
            .clone()
            .oneshot(Request::get("/v1/approvals").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let approvals = response_json(approvals).await;
        assert_eq!(approvals["discord_human_gates"], json!([]));
        assert_eq!(approvals["github_merges"], json!([]));
        let approval = &approvals["approvals"][0];
        let node_id = approval["node_id"].as_str().unwrap();
        let digest = approval["action_sha256"].as_str().unwrap();

        let conflict = app
            .clone()
            .oneshot(
                Request::post(format!("/v1/runs/{run_id}/approvals/{node_id}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "decision": "approve",
                            "action_sha256": "00".repeat(32),
                            "decided_by": "integration-test"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(conflict.status(), StatusCode::CONFLICT);

        let approved = app
            .clone()
            .oneshot(
                Request::post(format!("/v1/runs/{run_id}/approvals/{node_id}"))
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({
                            "decision": "approve",
                            "action_sha256": digest,
                            "decided_by": "integration-test"
                        })
                        .to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(approved.status(), StatusCode::OK);
        let approved = response_json(approved).await;
        assert_eq!(approved["status"], "succeeded");
        assert!(
            approved["events"]
                .as_array()
                .unwrap()
                .iter()
                .any(|event| event["kind"] == "approval.approved")
        );
    }
}
