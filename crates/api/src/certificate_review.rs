use axum::http::HeaderMap;

#[cfg(feature = "canary-review-decisions")]
use super::ApprovalDecision;

#[cfg(feature = "canary-review-decisions")]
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

#[cfg(any(feature = "docker-review-rehearsal", feature = "private-review"))]
pub(crate) mod deployment {
    use std::{
        os::unix::fs::PermissionsExt,
        path::PathBuf,
        sync::Arc,
        time::{Duration, Instant},
    };

    use autofactum_worker::{OfflineDockerEvidenceConfig, inspect_docker_review};
    use axum::{
        Json, Router,
        extract::{DefaultBodyLimit, OriginalUri, Path, State},
        http::{HeaderMap, StatusCode, Uri},
        middleware,
        response::{IntoResponse, Response},
        routing::{get, post},
    };
    use tokio::{net::UnixListener, sync::Mutex};
    use uuid::Uuid;

    use super::principal;
    use crate::{ApprovalDecision, PgRunRepository, RunId, parse_digest};

    const NODE: &str = "pr";
    const TTL: Duration = Duration::from_secs(300);

    #[cfg(feature = "private-review")]
    include!("private_listener.rs");

    struct Review {
        token: Uuid,
        request: Uuid,
        digest: [u8; 32],
        actor: String,
        expires: Instant,
    }

    struct Perimeter {
        repo: PgRunRepository,
        run: Uuid,
        root: PathBuf,
        evidence: OfflineDockerEvidenceConfig,
        #[cfg(feature = "private-review")]
        enrollment: Option<Enrollment>,
        // One reviewer principal and one Run. Restart invalidates unconsumed
        // inspections. This lock also bounds concurrent recovery/OCR work.
        review: Mutex<Option<Review>>,
    }

    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct InspectedDecision {
        decision: ApprovalDecision,
        action_sha256: String,
        inspection_id: Uuid,
    }

    #[cfg(feature = "docker-review-rehearsal")]
    pub(crate) fn socket(
        repo: PgRunRepository,
        run: Uuid,
        root: PathBuf,
        evidence: OfflineDockerEvidenceConfig,
    ) -> anyhow::Result<(UnixListener, Router)> {
        let app = router(Perimeter {
            repo,
            run,
            root,
            evidence,
            #[cfg(feature = "private-review")]
            enrollment: None,
            review: Mutex::new(None),
        });
        // The parent is a disposable 0700 directory. Both services run as
        // the same unprivileged UID; no other service mounts this directory.
        let path = "/decision/review.sock";
        let socket = UnixListener::bind(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok((socket, app))
    }

    fn router(state: Perimeter) -> Router {
        Router::new()
            .route("/v1/runs/{run_id}/approvals/pr", post(decide))
            .route(
                "/v1/runs/{run_id}/approvals/pr/review/{digest}",
                get(inspect),
            )
            .layer(DefaultBodyLimit::max(1024))
            .layer(middleware::map_response(
                |mut response: Response| async move {
                    let headers = response.headers_mut();
                    headers.insert("cache-control", "private, no-store".parse().unwrap());
                    headers.insert("x-content-type-options", "nosniff".parse().unwrap());
                    headers.insert("referrer-policy", "no-referrer".parse().unwrap());
                    response
                },
            ))
            .with_state(Arc::new(state))
    }

    impl Perimeter {
        fn authenticate(
            &self,
            headers: &HeaderMap,
            run: &str,
            uri: &Uri,
            suffix: &str,
        ) -> Result<String, StatusCode> {
            #[cfg(feature = "private-review")]
            let actor = if let Some(enrollment) = &self.enrollment {
                enrollment.authorize(headers)?
            } else {
                principal(headers).ok_or(StatusCode::FORBIDDEN)?.to_owned()
            };
            #[cfg(not(feature = "private-review"))]
            let actor = principal(headers).ok_or(StatusCode::FORBIDDEN)?.to_owned();
            if run != self.run.to_string()
                || uri.path_and_query().map(|value| value.as_str())
                    != Some(&format!("/v1/runs/{run}/approvals/pr{suffix}"))
            {
                return Err(StatusCode::NOT_FOUND);
            }
            Ok(actor)
        }

        async fn pending(&self, digest: &[u8; 32]) -> Result<Uuid, StatusCode> {
            self.repo
                .pending_manual_request_id(RunId::from_uuid(self.run), NODE, digest)
                .await
                .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?
                .ok_or(StatusCode::CONFLICT)
        }

        async fn verify(
            &self,
            digest: &[u8; 32],
            include_payload: bool,
        ) -> Result<Option<serde_json::Value>, StatusCode> {
            inspect_docker_review(
                &self.repo,
                &self.root,
                RunId::from_uuid(self.run),
                NODE,
                digest,
                self.evidence.clone(),
                include_payload,
            )
            .await
            .map_err(|_| StatusCode::CONFLICT)
        }
    }

    async fn inspect(
        State(state): State<Arc<Perimeter>>,
        Path((run, digest)): Path<(String, String)>,
        OriginalUri(uri): OriginalUri,
        headers: HeaderMap,
        method: axum::http::Method,
    ) -> Result<Response, StatusCode> {
        if method != axum::http::Method::GET {
            return Err(StatusCode::METHOD_NOT_ALLOWED);
        }
        let suffix = format!("/review/{digest}");
        let actor = state.authenticate(&headers, &run, &uri, &suffix)?;
        if digest.len() != 64
            || !digest
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(StatusCode::NOT_FOUND);
        }
        let digest = parse_digest(&digest).map_err(|_| StatusCode::NOT_FOUND)?;
        let mut latest = state.review.try_lock().map_err(|_| StatusCode::CONFLICT)?;
        let request = state.pending(&digest).await?;
        let mut body = state
            .verify(&digest, true)
            .await?
            .ok_or(StatusCode::CONFLICT)?;
        if state.pending(&digest).await? != request {
            return Err(StatusCode::CONFLICT);
        }
        state.authenticate(&headers, &run, &uri, &suffix)?;
        let token = Uuid::new_v4();
        *latest = Some(Review {
            token,
            request,
            digest,
            actor,
            expires: Instant::now() + TTL,
        });
        body["inspectionId"] = serde_json::json!(token);
        Ok(Json(body).into_response())
    }

    async fn decide(
        State(state): State<Arc<Perimeter>>,
        Path(run): Path<String>,
        OriginalUri(uri): OriginalUri,
        headers: HeaderMap,
        Json(decision): Json<InspectedDecision>,
    ) -> Result<StatusCode, StatusCode> {
        let actor = state.authenticate(&headers, &run, &uri, "")?;
        let digest = parse_digest(&decision.action_sha256).map_err(|_| StatusCode::BAD_REQUEST)?;
        let mut latest = state.review.try_lock().map_err(|_| StatusCode::CONFLICT)?;
        let Some(review) = latest.as_ref().filter(|review| {
            review.token == decision.inspection_id
                && review.digest == digest
                && review.actor == actor
                && review.expires > Instant::now()
        }) else {
            return Err(StatusCode::CONFLICT);
        };
        let request = review.request;
        let expires = review.expires;
        // Consume before revalidation/commit, including on stale authority.
        // After uncertainty a reviewer must inspect again, not replay.
        *latest = None;
        if state.pending(&digest).await? != request {
            return Err(StatusCode::CONFLICT);
        }
        state.verify(&digest, false).await?;
        state.authenticate(&headers, &run, &uri, "")?;
        if expires <= Instant::now() {
            return Err(StatusCode::CONFLICT);
        }
        state
            .repo
            .decide_inspected_manual_request(
                RunId::from_uuid(state.run),
                NODE,
                &digest,
                request,
                &actor,
                matches!(decision.decision, ApprovalDecision::Approve),
            )
            .await
            .map_err(|_| StatusCode::CONFLICT)?;
        Ok(StatusCode::NO_CONTENT)
    }
    #[tokio::test]
    async fn private_router_denies_unverified_and_alternate_requests_before_database_access() {
        use axum::{body::Body, http::Request};
        use tower::ServiceExt;
        let run = Uuid::now_v7();
        let app = router(Perimeter {
            repo: PgRunRepository::new(
                sqlx::postgres::PgPoolOptions::new()
                    .connect_lazy("postgresql://fixture@127.0.0.1:1/unused")
                    .unwrap(),
            ),
            run,
            root: "/unused".into(),
            evidence: OfflineDockerEvidenceConfig {
                root: "/unused".into(),
                tesseract: "/unused".into(),
                tessdata: "/unused".into(),
            },
            #[cfg(feature = "private-review")]
            enrollment: None,
            review: Mutex::new(None),
        });
        let route = format!("/v1/runs/{run}/approvals/pr");
        let digest = "a".repeat(64);
        let preview = format!("{route}/review/{digest}");
        let request = |method: &str, url: &str, principals: &[&str], body: Option<String>| {
            let mut b = Request::builder()
                .method(method)
                .uri(url)
                .header("content-type", "application/json");
            for value in principals {
                b = b.header("x-canary-principal", *value);
            }
            b.body(body.map(Body::from).unwrap_or_else(Body::empty))
                .unwrap()
        };
        let trusted = ["canary-reviewer"];
        for (request, expected) in [
            (request("GET", &preview, &[], None), StatusCode::FORBIDDEN),
            (
                request("GET", &preview, &["spoof"], None),
                StatusCode::FORBIDDEN,
            ),
            (
                request(
                    "GET",
                    &preview,
                    &["canary-reviewer", "canary-reviewer"],
                    None,
                ),
                StatusCode::FORBIDDEN,
            ),
            (
                request("HEAD", &preview, &trusted, None),
                StatusCode::METHOD_NOT_ALLOWED,
            ),
            (
                request("GET", &format!("{preview}?other=1"), &trusted, None),
                StatusCode::NOT_FOUND,
            ),
            (
                request(
                    "GET",
                    &preview.replace(&run.to_string(), &Uuid::new_v4().to_string()),
                    &trusted,
                    None,
                ),
                StatusCode::NOT_FOUND,
            ),
        ] {
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), expected);
            assert_eq!(response.headers()["cache-control"], "private, no-store");
        }
        for decision in ["approve", "reject"] {
            let body = serde_json::json!({"decision":decision,"action_sha256":digest,"inspection_id":Uuid::nil()});
            let mut spoofed = body.clone();
            spoofed["decided_by"] = serde_json::json!("spoof");
            for (url, body, expected) in [
                (route.clone(), body.clone(), StatusCode::CONFLICT),
                (route.replace("/pr", "/test"), body, StatusCode::NOT_FOUND),
                (route.clone(), spoofed, StatusCode::UNPROCESSABLE_ENTITY),
            ] {
                let response = app
                    .clone()
                    .oneshot(request("POST", &url, &trusted, Some(body.to_string())))
                    .await
                    .unwrap();
                assert_eq!(response.status(), expected);
            }
        }
    }
}
