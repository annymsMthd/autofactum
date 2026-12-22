use std::{net::SocketAddr, str::FromStr};

use autofactum_domain::{BlueprintVersionId, RunId};
use autofactum_runtime::{FixtureScheduler, SchedulerError};
use autofactum_storage::{NewBlueprintVersion, NewRun, PgRunRepository, StoreError};
use autofactum_workflow_schema::Blueprint;
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Clone)]
pub struct ApiState {
    repository: PgRunRepository,
    pool: PgPool,
}

impl ApiState {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self {
            repository: PgRunRepository::new(pool.clone()),
            pool,
        }
    }
}

pub fn router(state: ApiState) -> Router {
    Router::new()
        .route("/", get(factory_floor))
        .route("/health", get(health))
        .route("/ready", get(readiness))
        .route("/v1/runs", get(list_runs).post(create_run))
        .route("/v1/runs/{run_id}", get(get_run))
        .route("/v1/approvals", get(list_approvals))
        .route(
            "/v1/runs/{run_id}/approvals/{node_id}",
            post(decide_approval),
        )
        .with_state(state)
}

pub async fn serve(state: ApiState, address: SocketAddr) -> anyhow::Result<()> {
    let listener = tokio::net::TcpListener::bind(address).await?;
    axum::serve(listener, router(state)).await?;
    Ok(())
}

async fn factory_floor() -> Html<&'static str> {
    Html(include_str!("../assets/factory-floor.html"))
}

async fn health() -> Json<Value> {
    Json(json!({"status": "ok"}))
}

async fn readiness(State(state): State<ApiState>) -> Result<Json<Value>, ApiError> {
    sqlx::query("SELECT 1").execute(&state.pool).await?;
    Ok(Json(json!({"status": "ready"})))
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
    let events = state.repository.load_events(run_id).await?;
    let nodes = state.repository.load_node_executions(run_id).await?;

    Ok(Json(json!({
        "id": run.id,
        "blueprint_version_id": run.blueprint_version_id,
        "status": run.status,
        "revision": run.revision,
        "input": run.input,
        "events": events.into_iter().map(|event| json!({
            "sequence": event.sequence,
            "kind": event.kind,
            "payload": event.payload,
        })).collect::<Vec<_>>(),
        "nodes": nodes.into_iter().map(|node| json!({
            "id": node.node_id,
            "status": node.status.as_str(),
            "attempt": node.attempt,
            "output": node.output,
        })).collect::<Vec<_>>(),
    })))
}

async fn list_approvals(State(state): State<ApiState>) -> Result<Json<Value>, ApiError> {
    let approvals = state.repository.list_pending_approvals().await?;
    Ok(Json(json!({
        "approvals": approvals.into_iter().map(|approval| json!({
            "run_id": approval.run_id,
            "node_id": approval.node_id,
            "policy": approval.policy,
            "action_sha256": hex_digest(&approval.action_sha256),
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

async fn decide_approval(
    State(state): State<ApiState>,
    Path((run_id, node_id)): Path<(String, String)>,
    Json(request): Json<ApprovalRequest>,
) -> Result<Json<Value>, ApiError> {
    let run_id = parse_run_id(&run_id)?;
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
            let blueprint: Blueprint = serde_json::from_value(stored.definition)?;
            FixtureScheduler::new(state.repository.clone())
                .advance(run_id, &blueprint, false)
                .await?;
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
            Self::Store(_) | Self::Scheduler(_) | Self::Database(_) => {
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
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use http_body_util::BodyExt;
    use serde_json::{Value, json};
    use sqlx::PgPool;
    use tower::ServiceExt;

    use super::{ApiState, router};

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
    async fn run_lifecycle_is_available_through_http(pool: PgPool) {
        let app = router(ApiState::new(pool));

        let factory_floor = app
            .clone()
            .oneshot(Request::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(factory_floor.status(), StatusCode::OK);
        let factory_floor_body = factory_floor
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        assert!(
            std::str::from_utf8(&factory_floor_body)
                .unwrap()
                .contains("Factory Floor")
        );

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
