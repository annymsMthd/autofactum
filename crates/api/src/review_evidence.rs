use std::{future::Future, path::Path as FsPath, pin::Pin};

use autofactum_github_adapter::ExactGithubPublisher;
use autofactum_storage::CandidateEvidencePublication;
use autofactum_worker::artifact_staging::{
    EvidenceAccess, ReviewEvidenceStore, artifact_pr_head_branch,
};

use super::*;

type HeadResult = Pin<Box<dyn Future<Output = bool> + Send>>;
type HeadCheck = dyn Fn(String, u64, String, String) -> HeadResult + Send + Sync;

#[derive(Clone)]
pub(super) struct Downloads {
    store: Arc<ReviewEvidenceStore>,
    check_head: Arc<HeadCheck>,
}

impl Downloads {
    pub(super) fn new(
        root: &FsPath,
        ui: &FsPath,
        credentials: Arc<StoredGithubCredentialProvider>,
    ) -> anyhow::Result<Self> {
        Self::with_provider(root, ui, ExactGithubPublisher::new(credentials)?)
    }

    pub(super) fn with_provider(
        root: &FsPath,
        ui: &FsPath,
        provider: ExactGithubPublisher<StoredGithubCredentialProvider>,
    ) -> anyhow::Result<Self> {
        let ui = ui.canonicalize().unwrap_or_else(|_| ui.to_owned());
        let published = root.join("published");
        anyhow::ensure!(
            root.is_absolute()
                && root.canonicalize()? == root
                && published.canonicalize()? == published
                && !root.starts_with(&ui)
                && !ui.starts_with(root),
            "invalid private evidence download root"
        );
        // Validate both directories as private; only retain the published handle.
        ReviewEvidenceStore::open(root)?;
        let store = Arc::new(ReviewEvidenceStore::open(&published)?);
        let provider = Arc::new(provider);
        let check_head: Arc<HeadCheck> = Arc::new(move |repository, number, branch, head| {
            let provider = provider.clone();
            Box::pin(async move {
                provider
                    .matches_live_review_head(&repository, number, &branch, &head)
                    .await
                    == Ok(true)
            })
        });
        Ok(Self { store, check_head })
    }
}

#[derive(PartialEq, Eq)]
struct AuthorizedRun {
    run: RunId,
    repository: String,
    node: String,
    number: i64,
    head: String,
    action: Vec<u8>,
    record: Vec<u8>,
    installation: i64,
    app: i64,
    pem: Vec<u8>,
    revision: i64,
}

impl EvidenceAccess for AuthorizedRun {
    fn can_read_run(&self, run: RunId, repository: &str) -> bool {
        self.run == run && self.repository == repository
    }
}

async fn authorized_run(
    pool: &PgPool,
    factory_id: Uuid,
    run: RunId,
    token: &[u8; 32],
) -> Option<AuthorizedRun> {
    let row = sqlx::query(
        "SELECT p.*, g.installation_id, g.app_id, g.pem_sha256, r.revision
         FROM candidate_evidence_publications p
         JOIN candidate_evidence_read_grants acl
           ON (acl.factory_id, acl.run_id, acl.repository) =
              (p.factory_id, p.run_id, p.repository)
         JOIN workflow_runs r
           ON (r.factory_id, r.id) = (p.factory_id, p.run_id)
         JOIN node_executions n
           ON (n.factory_id, n.run_id, n.node_id) =
              (p.factory_id, p.run_id, p.node_id)
         JOIN approval_requests a
           ON (a.factory_id, a.run_id, a.node_id) =
              (p.factory_id, p.run_id, p.node_id)
         JOIN automation_settings s
           ON s.factory_id = p.factory_id AND s.singleton
          AND s.target_repository = p.repository
         JOIN github_app_connections g
           ON g.factory_id = p.factory_id AND g.singleton
          AND g.repositories ? p.repository
         WHERE p.factory_id = $1 AND p.run_id = $2
           AND acl.token_sha256 = $3 AND acl.expires_at > now()
           AND r.status IN ('running', 'succeeded')
           AND r.input->>'repository' = p.repository
           AND n.status = 'succeeded'
           AND n.output->'number' = to_jsonb(p.pull_request_number)
           AND n.output->>'headSha' = p.head_sha
           AND a.policy = 'manual' AND a.status = 'approved'
           AND a.action_sha256 = p.action_sha256 AND a.decided_at <= a.expires_at
           AND g.installation_id IS NOT NULL",
    )
    .bind(factory_id)
    .bind(run.into_uuid())
    .bind(token.as_slice())
    .fetch_optional(pool)
    .await
    .ok()??;
    Some(AuthorizedRun {
        run,
        repository: row.try_get("repository").ok()?,
        node: row.try_get("node_id").ok()?,
        number: row.try_get("pull_request_number").ok()?,
        head: row.try_get("head_sha").ok()?,
        action: row.try_get("action_sha256").ok()?,
        record: row.try_get("record_sha256").ok()?,
        installation: row.try_get("installation_id").ok()?,
        app: row.try_get("app_id").ok()?,
        pem: row.try_get("pem_sha256").ok()?,
        revision: row.try_get("revision").ok()?,
    })
}

fn credential(headers: &HeaderMap) -> Option<[u8; 32]> {
    let mut values = headers.get_all(axum::http::header::AUTHORIZATION).iter();
    let (scheme, token) = values.next()?.to_str().ok()?.split_once(' ')?;
    if values.next().is_some()
        || !scheme.eq_ignore_ascii_case("Bearer")
        || token.len() != 64
        || !token
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    Some(Sha256::digest(token.as_bytes()).into())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Catalog {
    repository: String,
    number: u64,
    head_sha: String,
    names: Vec<String>,
}

enum RequestKind {
    Catalog,
    Image {
        name: String,
        exact: Option<(u64, String)>,
    },
}

async fn fetch(
    state: &ApiState,
    headers: &HeaderMap,
    run: &str,
    request: RequestKind,
) -> Option<Response> {
    let downloads = state.evidence.as_ref()?;
    let token = credential(headers)?;
    let run = parse_run_id(run).ok()?;
    let factory_id = state.repository.factory_id().await.ok()?.into_uuid();
    let access = authorized_run(&state.pool, factory_id, run, &token).await?;
    let number = u64::try_from(access.number).ok()?;
    if let RequestKind::Image {
        exact: Some((expected_number, ref expected_head)),
        ..
    } = request
        && (expected_number != number || expected_head != &access.head)
    {
        return None;
    }
    if !(downloads.check_head)(
        access.repository.clone(),
        number,
        artifact_pr_head_branch(run, &access.node),
        access.head.clone(),
    )
    .await
    {
        return None;
    }
    let publication = CandidateEvidencePublication {
        repository: access.repository.clone(),
        pull_request_number: access.number,
        head_sha: access.head.clone(),
        action_sha256: access.action.as_slice().try_into().ok()?,
        record_sha256: access.record.as_slice().try_into().ok()?,
    };
    let store = downloads.store.clone();
    let (access, response) = tokio::task::spawn_blocking(move || {
        let response = match request {
            RequestKind::Catalog => {
                let names = store
                    .list_published(&access, run, &access.node, &publication)
                    .ok()?;
                Json(Catalog {
                    repository: access.repository.clone(),
                    number,
                    head_sha: access.head.clone(),
                    names,
                })
                .into_response()
            }
            RequestKind::Image { name, .. } => {
                let image = store
                    .retrieve_published(&access, run, &access.node, &publication, &name)
                    .ok()?;
                (
                    [(axum::http::header::CONTENT_TYPE, image.media_type)],
                    image.bytes,
                )
                    .into_response()
            }
        };
        Some((access, response))
    })
    .await
    .ok()??;
    // Revocation, Run transitions, and installation/receipt changes during
    // network and disk reads must not silently release metadata or bytes.
    (authorized_run(&state.pool, factory_id, run, &token).await? == access).then_some(response)
}

pub(super) async fn catalog(
    State(state): State<ApiState>,
    headers: HeaderMap,
    path: Result<Path<String>, axum::extract::rejection::PathRejection>,
) -> Response {
    private_response(match path {
        Ok(Path(run)) => fetch(&state, &headers, &run, RequestKind::Catalog).await,
        Err(_) => None,
    })
}

pub(super) async fn download(
    State(state): State<ApiState>,
    headers: HeaderMap,
    path: Result<Path<(String, String)>, axum::extract::rejection::PathRejection>,
) -> Response {
    private_response(match path {
        Ok(Path((run, name))) => {
            fetch(
                &state,
                &headers,
                &run,
                RequestKind::Image { name, exact: None },
            )
            .await
        }
        Err(_) => None,
    })
}

pub(super) async fn download_exact(
    State(state): State<ApiState>,
    headers: HeaderMap,
    path: Result<Path<(String, u64, String, String)>, axum::extract::rejection::PathRejection>,
) -> Response {
    private_response(match path {
        Ok(Path((run, number, head, name))) => {
            fetch(
                &state,
                &headers,
                &run,
                RequestKind::Image {
                    name,
                    exact: Some((number, head)),
                },
            )
            .await
        }
        Err(_) => None,
    })
}

fn private_response(result: Option<Response>) -> Response {
    let mut response = result.unwrap_or_else(|| StatusCode::NOT_FOUND.into_response());
    let headers = response.headers_mut();
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        "private, no-store".parse().unwrap(),
    );
    headers.insert(axum::http::header::VARY, "Authorization".parse().unwrap());
    headers.insert(
        axum::http::header::X_CONTENT_TYPE_OPTIONS,
        "nosniff".parse().unwrap(),
    );
    headers.insert(
        axum::http::header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; sandbox".parse().unwrap(),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use autofactum_github_adapter::{GithubCredentialProvider, GithubToken};
    use axum::{
        body::{Body, to_bytes},
        http::{Method, Request},
    };
    use std::{fs, os::unix::fs::PermissionsExt, sync::Mutex};
    use tower::ServiceExt;

    const REPO: &str = "example/autofactum";
    const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SECRET: &str = "000000000000000000000000000000000000000000000000000000000000000a";
    const ACTION: [u8; 32] = [2; 32];

    struct FixtureToken;
    impl autofactum_github_adapter::GithubTargetPublicationCredential for FixtureToken {}

    impl GithubCredentialProvider for FixtureToken {
        async fn resolve(&self, repository: &str) -> Result<GithubToken, GithubOutputError> {
            assert_eq!(repository, REPO);
            Ok(GithubToken::new("mock-app-token".into()))
        }
    }

    #[derive(Serialize)]
    struct TestImage {
        name: &'static str,
        media_type: &'static str,
        sha256: [u8; 32],
        size: usize,
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    async fn db_status(pool: &PgPool, run: RunId) -> String {
        sqlx::query_scalar(
            "SELECT status FROM node_executions WHERE run_id = $1 AND node_id = 'pr'",
        )
        .bind(run.into_uuid())
        .fetch_one(pool)
        .await
        .unwrap()
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn private_download_requires_current_exact_lineage(pool: PgPool) {
        let run = RunId::new();
        let foreign = RunId::new();
        let root = tempfile::tempdir_in("/tmp").unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let state = ApiState::new(pool.clone());
        assert!(
            Downloads::new(root.path(), root.path(), state.github_credentials.clone()).is_err()
        );
        for path in [
            root.path().join("published"),
            root.path().join("published").join(hex(&ACTION)),
        ] {
            fs::create_dir(&path).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let slot = root.path().join("published").join(hex(&ACTION));
        // A complete still 1x1 PNG; worker preflight/publication is exercised
        // separately using the scheduler restart fixture.
        let image = [
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1,
            8, 4, 0, 0, 0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 100, 248, 15,
            0, 1, 5, 1, 1, 39, 24, 227, 102, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ];
        let descriptor = TestImage {
            name: "review.png",
            media_type: "image/png",
            sha256: Sha256::digest(image).into(),
            size: image.len(),
        };
        let images = [descriptor];
        let image_digest = Sha256::new()
            .chain_update(b"autofactum:review-evidence:v1\0")
            .chain_update(serde_json::to_vec(&images).unwrap())
            .finalize();
        let record = serde_json::to_vec(&json!({
            "version": 1, "action_sha256": ACTION, "pr_node": "pr",
            "test": { "test_node": "test", "runtime_sha256": vec![3; 32], "candidate": {
                "version": 1, "tree_sha": "b".repeat(40), "evidence_sha256": image_digest.to_vec(),
                "identity": {"run_id": run, "node_id": "implement", "repository": REPO,
                    "base_sha": "c".repeat(40), "batch_sha256": "d".repeat(64)}
            }},
            "pr": {"number": 7, "head_sha": HEAD},
            "images": images
        }))
        .unwrap();
        let image_path = slot.join(hex(&images[0].sha256));
        let receipt_path = slot.join("receipt.json");
        for (path, bytes) in [(&image_path, image.as_slice()), (&receipt_path, &record)] {
            fs::write(path, bytes).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        let db = &state.repository;
        let blueprint = BlueprintVersionId::new();
        db.insert_blueprint_version(&NewBlueprintVersion {
            id: blueprint,
            name: "fixture".into(),
            version: "x".into(),
            content_sha256: [0; 32],
            definition: json!({}),
        })
        .await
        .unwrap();
        let token = Sha256::digest(SECRET);
        for (id, repository) in [(run, REPO), (foreign, "foreign/repo")] {
            db.create_run(&NewRun {
                id,
                blueprint_version_id: blueprint,
                input_sha256: [0; 32],
                input: json!({"repository": repository}),
            })
            .await
            .unwrap();
            sqlx::query("INSERT INTO candidate_evidence_read_grants VALUES ($1, $2, $3, now() + interval '1 hour')")
                .bind(token.as_slice()).bind(id.into_uuid()).bind(repository).execute(&pool).await.unwrap();
        }
        let exec = |sql: &'static str| sqlx::raw_sql(sql).execute(&pool);
        exec("INSERT INTO automation_settings (target_repository, workflow_repository, workflow_path, workflow_ref)
              VALUES ('example/autofactum', 'example/autofactum', 'fixture', 'main');
              INSERT INTO github_app_connections (app_id, app_slug, installation_id, repositories, pem_sha256)
              VALUES (1, 'mock', 2, '[\"example/autofactum\"]', decode(repeat('00', 32), 'hex'));")
            .await.unwrap();
        sqlx::query("UPDATE workflow_runs SET status = 'running' WHERE id = $1")
            .bind(run.into_uuid())
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO node_executions (run_id, node_id, status) VALUES ($1, 'pr', 'running')",
        )
        .bind(run.into_uuid())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO approval_requests (id, run_id, node_id, policy, action_sha256, status, decided_at, decided_by, expires_at)
                     VALUES ($1, $2, 'pr', 'manual', $3, 'approved', now(), 'reviewer', now() + interval '1 hour')")
            .bind(RunId::new().into_uuid()).bind(run.into_uuid()).bind(ACTION.as_slice()).execute(&pool).await.unwrap();

        let live = json!({
            "number": 7, "state": "open",
            "head": {"sha": HEAD, "ref": artifact_pr_head_branch(run, "pr"), "repo": {"full_name": REPO}},
            "base": {"sha": "c".repeat(40), "ref": "main", "repo": {"full_name": REPO}},
        });
        let remote = Arc::new(Mutex::new((StatusCode::OK, live.clone(), 0)));
        let fixture = remote.clone();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new().route(
                    "/repos/example/autofactum/pulls/7",
                    get(move |headers: HeaderMap| {
                        let fixture = fixture.clone();
                        async move {
                            assert_eq!(headers["authorization"], "Bearer mock-app-token");
                            assert_eq!(headers["cache-control"], "no-cache, no-store");
                            let mut data = fixture.lock().unwrap();
                            data.2 += 1;
                            (data.0, Json(data.1.clone()))
                        }
                    }),
                ),
            )
            .await
            .unwrap();
        });
        let provider = Arc::new(
            ExactGithubPublisher::for_loopback_fixture(Arc::new(FixtureToken), &url).unwrap(),
        );
        let mut state = state;
        state.evidence = Some(Downloads {
            store: Arc::new(ReviewEvidenceStore::open(&root.path().join("published")).unwrap()),
            check_head: Arc::new(move |repository, number, branch, head| {
                let provider = provider.clone();
                Box::pin(async move {
                    provider
                        .matches_live_review_head(&repository, number, &branch, &head)
                        .await
                        == Ok(true)
                })
            }),
        });
        let app = router(state.clone());
        let request = |id: RunId, name: &str, credentials: Vec<&str>| {
            let mut builder = Request::builder()
                .method(Method::GET)
                .uri(format!("/v1/runs/{}/review-evidence{name}", id.into_uuid()));
            for credential in credentials {
                builder = builder.header("authorization", credential);
            }
            app.clone().oneshot(builder.body(Body::empty()).unwrap())
        };
        let valid = format!("Bearer {SECRET}");
        let denied = |response: Response| async move {
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(response.headers()["cache-control"], "private, no-store");
            assert!(
                to_bytes(response.into_body(), 2048)
                    .await
                    .unwrap()
                    .is_empty()
            );
        };

        // A file on disk and approved gate alone are not publication authority.
        denied(request(run, "", vec![&valid]).await.unwrap()).await;
        denied(request(run, "/review.png", vec![&valid]).await.unwrap()).await;
        assert_eq!(remote.lock().unwrap().2, 0);
        let publication = |pull_request_number| CandidateEvidencePublication {
            repository: REPO.into(),
            pull_request_number,
            head_sha: HEAD.into(),
            action_sha256: ACTION,
            record_sha256: Sha256::digest(&record).into(),
        };
        let output = json!({"number": 7, "headSha": HEAD});
        assert!(
            state
                .repository
                .complete_candidate_evidence(run, "pr", &output, &[0; 32], &publication(0))
                .await
                .is_err()
        );
        assert_eq!(db_status(&pool, run).await, "running");
        state
            .repository
            .complete_candidate_evidence(run, "pr", &output, &[0; 32], &publication(7))
            .await
            .unwrap();

        // A disabled Factory may contain an internally complete, overlapping
        // authorization chain, but this default-bound API must not route to it.
        let disabled_factory = Uuid::now_v7();
        let disabled_blueprint = BlueprintVersionId::new();
        let disabled_run = RunId::new();
        sqlx::query(
            "INSERT INTO factories(id, slug, display_name, is_default, enabled)
             VALUES($1, 'disabled-evidence', 'Disabled Evidence', false, false)",
        )
        .bind(disabled_factory)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO blueprint_versions
                (id, name, version, definition, content_sha256, factory_id)
             VALUES($1, 'disabled-fixture', 'one', '{}'::jsonb, $2, $3)",
        )
        .bind(disabled_blueprint.into_uuid())
        .bind([41_u8; 32].as_slice())
        .bind(disabled_factory)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO workflow_runs
                (id, blueprint_version_id, status, input, input_sha256, factory_id)
             VALUES($1, $2, 'succeeded', $3, $4, $5)",
        )
        .bind(disabled_run.into_uuid())
        .bind(disabled_blueprint.into_uuid())
        .bind(json!({"repository": REPO}))
        .bind([42_u8; 32].as_slice())
        .bind(disabled_factory)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO node_executions
                (run_id, node_id, status, output, factory_id)
             VALUES($1, 'pr', 'succeeded', $2, $3)",
        )
        .bind(disabled_run.into_uuid())
        .bind(&output)
        .bind(disabled_factory)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO approval_requests
                (id, run_id, node_id, policy, action_sha256, status,
                 decided_at, decided_by, expires_at, factory_id)
             VALUES($1, $2, 'pr', 'manual', $3, 'approved', now(),
                    'disabled-reviewer', now() + interval '1 hour', $4)",
        )
        .bind(RunId::new().into_uuid())
        .bind(disabled_run.into_uuid())
        .bind(ACTION.as_slice())
        .bind(disabled_factory)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO candidate_evidence_publications
                (run_id, node_id, repository, pull_request_number, head_sha,
                 action_sha256, record_sha256, factory_id)
             VALUES($1, 'pr', $2, 7, $3, $4, $5, $6)",
        )
        .bind(disabled_run.into_uuid())
        .bind(REPO)
        .bind(HEAD)
        .bind(ACTION.as_slice())
        .bind(Sha256::digest(&record).as_slice())
        .bind(disabled_factory)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO candidate_evidence_read_grants
                (token_sha256, run_id, repository, expires_at, factory_id)
             VALUES($1, $2, $3, now() + interval '1 hour', $4)",
        )
        .bind(token.as_slice())
        .bind(disabled_run.into_uuid())
        .bind(REPO)
        .bind(disabled_factory)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO automation_settings
                (singleton, target_repository, workflow_repository,
                 workflow_path, workflow_ref, factory_id)
             VALUES(true, $1, $1, 'fixture', 'main', $2)",
        )
        .bind(REPO)
        .bind(disabled_factory)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO github_app_connections
                (singleton, app_id, app_slug, installation_id, repositories,
                 pem_sha256, factory_id)
             VALUES(true, 41, 'disabled-app', 42, $1, $2, $3)",
        )
        .bind(json!([REPO]))
        .bind([43_u8; 32].as_slice())
        .bind(disabled_factory)
        .execute(&pool)
        .await
        .unwrap();
        assert!(
            authorized_run(
                &pool,
                state.repository.factory_id().await.unwrap().into_uuid(),
                disabled_run,
                &token.into(),
            )
            .await
            .is_none()
        );
        for credentials in [vec![], vec!["Bearer fake"], vec![&valid, &valid]] {
            denied(request(run, "/review.png", credentials).await.unwrap()).await;
        }
        denied(request(foreign, "/review.png", vec![&valid]).await.unwrap()).await;
        denied(request(foreign, "", vec![&valid]).await.unwrap()).await;
        denied(request(run, "", vec![]).await.unwrap()).await;
        denied(request(run, "", vec![&valid, &valid]).await.unwrap()).await;
        for path in [
            format!("/8/{HEAD}/review.png"),
            format!("/7/{}/review.png", "f".repeat(40)),
            format!("/invalid/{HEAD}/review.png"),
        ] {
            denied(request(run, &path, vec![&valid]).await.unwrap()).await;
        }
        assert_eq!(remote.lock().unwrap().2, 0);
        let catalog = request(run, "", vec![&valid]).await.unwrap();
        assert_eq!(catalog.status(), StatusCode::OK);
        assert_eq!(catalog.headers()["cache-control"], "private, no-store");
        assert_eq!(catalog.headers()["vary"], "Authorization");
        assert!(!catalog.headers().contains_key("etag"));
        assert_eq!(
            serde_json::from_slice::<Value>(&to_bytes(catalog.into_body(), 2048).await.unwrap())
                .unwrap(),
            json!({"repository": REPO, "number": 7, "headSha": HEAD, "names": ["review.png"]})
        );
        let exact_path = format!("/7/{HEAD}/review.png");
        let response = request(run, &exact_path, vec![&valid]).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "private, no-store");
        assert_eq!(response.headers()["content-type"], "image/png");
        assert_eq!(response.headers()["x-content-type-options"], "nosniff");
        assert!(!response.headers().contains_key("etag"));
        assert_eq!(
            to_bytes(response.into_body(), 2048).await.unwrap().as_ref(),
            &image
        );

        for (status, readback) in [
            (StatusCode::OK, json!({"number": 7, "head": {"sha": HEAD}})),
            (StatusCode::NOT_FOUND, live.clone()),
            (StatusCode::FOUND, live.clone()),
            (StatusCode::OK, {
                let mut old = live.clone();
                old["head"]["sha"] = json!("f".repeat(40));
                old
            }),
            (StatusCode::OK, {
                let mut foreign = live.clone();
                foreign["head"]["repo"]["full_name"] = json!("foreign/repo");
                foreign
            }),
            (StatusCode::OK, {
                let mut different = live.clone();
                different["number"] = json!(8);
                different
            }),
        ] {
            {
                let mut remote = remote.lock().unwrap();
                remote.0 = status;
                remote.1 = readback;
            }
            denied(request(run, "/review.png", vec![&valid]).await.unwrap()).await;
            denied(request(run, "", vec![&valid]).await.unwrap()).await;
        }
        {
            let mut remote = remote.lock().unwrap();
            remote.0 = StatusCode::OK;
            remote.1 = live;
        }
        denied(request(run, "/missing.png", vec![&valid]).await.unwrap()).await;
        denied(
            request(run, "/%2e%2e%2freceipt.json", vec![&valid])
                .await
                .unwrap(),
        )
        .await;
        fs::write(&image_path, [7; 12]).unwrap();
        denied(request(run, "/review.png", vec![&valid]).await.unwrap()).await;
        fs::write(&image_path, image).unwrap();
        fs::write(&receipt_path, b"{}").unwrap();
        denied(request(run, "", vec![&valid]).await.unwrap()).await;
        denied(request(run, "/review.png", vec![&valid]).await.unwrap()).await;
        fs::write(&receipt_path, record).unwrap();

        let reads = remote.lock().unwrap().2;
        exec("UPDATE github_app_connections SET repositories = '[]'")
            .await
            .unwrap();
        denied(request(run, "/review.png", vec![&valid]).await.unwrap()).await;
        exec(
            "UPDATE github_app_connections SET repositories = '[\"example/autofactum\"]';
              UPDATE candidate_evidence_read_grants SET repository = 'foreign/repo'",
        )
        .await
        .unwrap();
        denied(request(run, "/review.png", vec![&valid]).await.unwrap()).await;
        exec("UPDATE candidate_evidence_read_grants SET repository = 'example/autofactum', expires_at = now()").await.unwrap();
        denied(request(run, "/review.png", vec![&valid]).await.unwrap()).await;
        assert_eq!(remote.lock().unwrap().2, reads);
        exec("UPDATE candidate_evidence_read_grants SET expires_at = now() + interval '1 hour'")
            .await
            .unwrap();
        let revoking_pool = pool.clone();
        let downloads = state.evidence.as_mut().unwrap();
        downloads.check_head = Arc::new(move |_, _, _, _| {
            let pool = revoking_pool.clone();
            Box::pin(async move {
                sqlx::query("DELETE FROM candidate_evidence_read_grants")
                    .execute(&pool)
                    .await
                    .unwrap();
                true
            })
        });
        let response = router(state)
            .oneshot(
                Request::builder()
                    .uri(format!("/v1/runs/{}/review-evidence", run.into_uuid()))
                    .header("authorization", &valid)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        denied(response).await;
        server.abort();
    }
}
