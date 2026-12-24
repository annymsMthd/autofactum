use axum::http::HeaderMap;

use super::ApprovalDecision;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Decision {
    pub decision: ApprovalDecision,
    pub action_sha256: String,
}

// Accept only the single assertion injected by trusted mTLS ingress. Callers
// of this helper must use a Unix socket mounted only into that ingress.
pub(super) fn principal(headers: &HeaderMap) -> Option<&'static str> {
    const PRINCIPAL: &str = "canary-reviewer";
    let mut values = headers.get_all("x-canary-principal").iter();
    match (values.next(), values.next()) {
        (Some(value), None) if value.as_bytes() == PRINCIPAL.as_bytes() => Some(PRINCIPAL),
        _ => None,
    }
}

#[cfg(feature = "docker-review-rehearsal")]
pub(super) use deployment::socket as deployment_socket;

#[cfg(feature = "docker-review-rehearsal")]
mod deployment {
    use std::os::unix::fs::PermissionsExt;

    use axum::{
        Json, Router,
        extract::{DefaultBodyLimit, Path, State},
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use tokio::net::UnixListener;
    use uuid::Uuid;

    use super::{ApprovalDecision, Decision, principal};
    use crate::{ApiError, PgRunRepository, RunId, parse_digest};

    pub(crate) fn socket(
        repo: PgRunRepository,
        run: Uuid,
    ) -> anyhow::Result<(UnixListener, Router)> {
        let app = Router::new()
            .route("/v1/runs/{run_id}/approvals/pr", post(decide))
            .layer(DefaultBodyLimit::max(1024))
            .with_state((repo, run));
        // The parent is a disposable 0700 directory. Both services run as
        // the same unprivileged UID; no other service mounts this directory.
        let path = "/decision/review.sock";
        let socket = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok((socket, app))
    }

    async fn decide(
        State((repo, selected)): State<(PgRunRepository, Uuid)>,
        Path(run): Path<String>,
        headers: HeaderMap,
        Json(request): Json<Decision>,
    ) -> Result<StatusCode, ApiError> {
        let Some(actor) = principal(&headers) else {
            return Ok(StatusCode::FORBIDDEN);
        };
        if run != selected.to_string() {
            return Ok(StatusCode::NOT_FOUND);
        }
        let digest = parse_digest(&request.action_sha256)?;
        let run = RunId::from_uuid(selected);
        // Storage atomically matches the pending approval and exact digest;
        // only the ordinary continuous worker can continue the Run.
        match request.decision {
            ApprovalDecision::Approve => repo.approve_node(run, "pr", &digest, actor).await?,
            ApprovalDecision::Reject => repo.reject_node(run, "pr", &digest, actor).await?,
        };
        Ok(StatusCode::NO_CONTENT)
    }
}
