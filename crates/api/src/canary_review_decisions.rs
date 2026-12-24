//! One-shot synthetic #87 rehearsal. This router is never merged with the
//! normal API and has no scheduler, provider clients, or publication routes.

use std::os::unix::fs::PermissionsExt;

use anyhow::ensure;
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

use super::{ApiError, ApprovalDecision, PgRunRepository, RunId, parse_digest};

const PRINCIPAL: &str = "canary-reviewer";
const NODE: &str = "synthetic-review";
const CASES: [(&str, &str); 2] = [
    (
        "00000000-0000-4000-8000-000000000087",
        "canary-87 synthetic action A",
    ),
    (
        "00000000-0000-4000-8000-000000000088",
        "canary-87 synthetic action B",
    ),
];

pub async fn serve(pool: PgPool) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("LOCK TABLE blueprint_versions IN EXCLUSIVE MODE")
        .execute(&mut *tx)
        .await?;
    ensure!(
        sqlx::query_scalar::<_, bool>(
            "SELECT current_database() = 'canary'
                 AND NOT EXISTS (SELECT 1 FROM blueprint_versions)
                 AND NOT EXISTS (SELECT 1 FROM automation_settings)
                 AND NOT EXISTS (SELECT 1 FROM github_app_connections)
                 AND NOT EXISTS (SELECT 1 FROM github_merge_app_connections)
                 AND NOT EXISTS (SELECT 1 FROM model_provider_connections)
                 AND NOT EXISTS (SELECT 1 FROM discord_connections)",
        )
        .fetch_one(&mut *tx)
        .await?,
        "synthetic review requires a fresh disposable canary database"
    );

    // Deliberately not an executable blueprint. There is no worker in this mode.
    let blueprint = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO blueprint_versions (id, name, version, definition, content_sha256)
         VALUES ($1, 'canary-87-synthetic-only', '1', '{}', $2)",
    )
    .bind(blueprint)
    .bind(Sha256::digest(b"{}").as_slice())
    .execute(&mut *tx)
    .await?;

    for (id, action) in CASES {
        let run = Uuid::parse_str(id)?;
        let digest = Sha256::digest(action.as_bytes());
        sqlx::query(
            "INSERT INTO workflow_runs (id, blueprint_version_id, status, input, input_sha256)
             VALUES ($1, $2, 'awaiting_approval', '{}', $3)",
        )
        .bind(run)
        .bind(blueprint)
        .bind(Sha256::digest(b"{}").as_slice())
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO node_executions (run_id, node_id, status)
             VALUES ($1, $2, 'awaiting_approval')",
        )
        .bind(run)
        .bind(NODE)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO approval_requests (id, run_id, node_id, policy, action_sha256, expires_at)
             VALUES ($1, $2, $3, 'manual', $4, now() + interval '1 day')",
        )
        .bind(Uuid::now_v7())
        .bind(run)
        .bind(NODE)
        .bind(digest.as_slice())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    let app = Router::new()
        .route("/ready", get(|| async { StatusCode::NO_CONTENT }))
        .route("/v1/runs/{run_id}/approvals/{node_id}", post(decide))
        .layer(DefaultBodyLimit::max(1024))
        .with_state(PgRunRepository::new(pool));

    // Only trusted ingress mounts this socket (read-only), with no TCP API.
    // Its own server-generated header is the mTLS principal assertion.
    let path = "/decision/review.sock";
    let listener = tokio::net::UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    axum::serve(listener, app).await?;
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Decision {
    decision: ApprovalDecision,
    action_sha256: String,
}

async fn decide(
    State(repo): State<PgRunRepository>,
    Path((run, node)): Path<(String, String)>,
    headers: HeaderMap,
    Json(request): Json<Decision>,
) -> Result<StatusCode, ApiError> {
    let mut principals = headers.get_all("x-canary-principal").iter();
    let actor = match (principals.next(), principals.next()) {
        (Some(value), None) if value.as_bytes() == PRINCIPAL.as_bytes() => PRINCIPAL,
        _ => return Ok(StatusCode::FORBIDDEN),
    };
    let Some((_, action)) = CASES.iter().find(|(id, _)| *id == run && node == NODE) else {
        return Ok(StatusCode::NOT_FOUND);
    };
    let digest = parse_digest(&request.action_sha256)?;
    if digest.as_slice() != Sha256::digest(action.as_bytes()).as_slice() {
        return Ok(StatusCode::CONFLICT);
    }
    let id = RunId::from_uuid(Uuid::parse_str(&run).expect("fixed fixture ID"));

    // The storage transaction independently checks the pending row and digest.
    // Do not call the normal approval handler: it can advance a scheduler.
    match request.decision {
        ApprovalDecision::Approve => repo.approve_node(id, NODE, &digest, actor).await?,
        ApprovalDecision::Reject => repo.reject_node(id, NODE, &digest, actor).await?,
    };
    Ok(StatusCode::NO_CONTENT)
}
