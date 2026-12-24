use super::*;
use autofactum_github_adapter::{GithubOutputError, GithubToken};
use axum::{
    body::to_bytes,
    extract::Request,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::sync::Mutex;

const HEAD: &str = "dddddddddddddddddddddddddddddddddddddddd";
const BLOB: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";

struct Credentials;
impl GithubCredentialProvider for Credentials {
    async fn resolve(&self, repository: &str) -> Result<GithubToken, GithubOutputError> {
        assert_eq!(repository, REPOSITORY);
        Ok(GithubToken::new("fixture-scope".into()))
    }
}

struct Remote {
    base: String,
    base_tree: String,
    tree: String,
    branch: String,
    digest: String,
    message: Option<String>,
    published_ref: bool,
    pull: Option<Value>,
    reads: usize,
    writes: Vec<String>,
}

async fn github(State(remote): State<Arc<Mutex<Remote>>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    assert_eq!(parts.headers["authorization"], "Bearer fixture-scope");
    let path = parts
        .uri
        .path()
        .strip_prefix("/repos/fixture/repo")
        .unwrap();
    let bytes = to_bytes(body, 16384).await.unwrap();
    let mut remote = remote.lock().unwrap();
    let reference = |name: &str, sha: &str| json!({"ref": format!("refs/heads/{name}"), "object": {"type": "commit", "sha": sha}});
    let head_path = format!("/git/ref/heads/{}", remote.branch);
    let commit = |remote: &Remote| json!({"sha": HEAD, "tree": {"sha": remote.tree}, "parents": [{"sha": remote.base}], "message": remote.message});
    if parts.method == Method::GET {
        remote.reads += 1;
        let result = match path {
            "/git/ref/heads/main" => reference("main", &remote.base),
            p if p == head_path => {
                if !remote.published_ref {
                    return StatusCode::NOT_FOUND.into_response();
                }
                reference(&remote.branch, HEAD)
            }
            p if p == format!("/git/commits/{}", remote.base) => {
                json!({"sha": remote.base, "tree": {"sha": remote.base_tree}, "parents": [], "message": "base"})
            }
            p if p == format!("/git/commits/{HEAD}") => commit(&remote),
            "/pulls" => {
                assert!(
                    parts
                        .uri
                        .query()
                        .unwrap()
                        .starts_with("state=all&head=fixture%3Aautofactum%2Fartifact-")
                );
                json!(remote.pull.iter().collect::<Vec<_>>())
            }
            _ => panic!("unexpected GET {path}"),
        };
        return Json(result).into_response();
    }
    assert_eq!(parts.method, Method::POST);
    remote.writes.push(path.into());
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    let result = match path {
        "/git/blobs" => {
            assert_eq!(
                body,
                json!({"content": "dGVzdGVkCg==", "encoding": "base64"})
            );
            json!({"sha": BLOB})
        }
        "/git/trees" => {
            assert_eq!(
                body,
                json!({"base_tree": remote.base_tree, "tree": [
                    {"path": "hello.txt", "mode": "100644", "type": "blob", "sha": BLOB}
                ]})
            );
            json!({"sha": remote.tree})
        }
        "/git/commits" => {
            let message = format!(
                "Implement issue #80\n\n[autofactum:artifact-pr:v1:{}]",
                remote.digest
            );
            assert_eq!(
                body,
                json!({"message": message, "parents": [remote.base], "tree": remote.tree})
            );
            remote.message = Some(message);
            commit(&remote)
        }
        "/git/refs" => {
            assert_eq!(
                body,
                json!({"ref": format!("refs/heads/{}", remote.branch), "sha": HEAD})
            );
            assert!(!remote.published_ref);
            remote.published_ref = true;
            reference(&remote.branch, HEAD)
        }
        "/pulls" => {
            assert!(remote.published_ref && remote.pull.is_none());
            assert_eq!(body["title"], "Implement issue #80");
            assert_eq!(body["head"], remote.branch);
            assert_eq!(body["base"], "main");
            remote.pull = Some(json!({
                "number": 80, "html_url": "https://github.com/fixture/repo/pull/80",
                "title": body["title"], "body": body["body"], "state": "open",
                "head": {"ref": remote.branch, "sha": HEAD, "repo": {"full_name": REPOSITORY}},
                "base": {"ref": "main", "sha": remote.base, "repo": {"full_name": REPOSITORY}},
            }));
            return (StatusCode::CREATED, "{").into_response(); // accepted, lost acknowledgement
        }
        _ => panic!("unexpected POST {path}"),
    };
    (StatusCode::CREATED, Json(result)).into_response()
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn artifact_scheduler_exact_publication_approval_revocation_and_restart(pool: PgPool) {
    exact_publication(pool, false).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn artifact_scheduler_private_evidence_approval_and_restart(pool: PgPool) {
    exact_publication(pool, true).await;
}

async fn exact_publication(pool: PgPool, with_evidence: bool) {
    let mut fixture = Fixture::new(pool.clone()).await;
    let mut definition = serde_json::to_value(&fixture.bundle).unwrap();
    definition["workflow"]["spec"]["nodes"][2]["approval"] = json!({"policy":"manual"});
    fixture.bundle = serde_json::from_value(definition).unwrap();
    fixture.bundle.validate().unwrap();
    fixture.grant.blueprint_sha256 =
        digest_json(&serde_json::to_value(&fixture.bundle).unwrap()).unwrap();
    let producer_output = fixture.structured();
    fixture.init(producer_output.clone()).await;
    let db = &fixture.database;
    let id = fixture.grant.run_id;
    let run = db.load_run(id).await.unwrap();
    db.save_automation_settings(&AutomationSettingsRecord {
        target_repository: REPOSITORY.into(),
        workflow_repository: fixture.bundle.source.repository.clone(),
        workflow_path: fixture.bundle.source.path.clone(),
        workflow_ref: "main".into(),
        approval_scope: None,
    })
    .await
    .unwrap();
    db.save_github_app_connection(1, "fixture", &[0; 32])
        .await
        .unwrap();
    db.set_github_installation(1).await.unwrap();
    db.set_github_repositories(&[REPOSITORY.into()])
        .await
        .unwrap();
    fs::set_permissions(fixture.root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["grants", "scratch"] {
        fs::create_dir(fixture.root.path().join(name)).unwrap();
        fs::set_permissions(
            fixture.root.path().join(name),
            fs::Permissions::from_mode(0o700),
        )
        .unwrap();
    }
    let path = fixture
        .root
        .path()
        .join("grants")
        .join(format!("{}.json", id.into_uuid()));
    let hex = |bytes: [u8; 32]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let mut grant_file = json!({
        "runId": id, "runInputSha256": hex(run.input_sha256),
        "blueprintSha256": hex(fixture.grant.blueprint_sha256), "repository": REPOSITORY,
        "inspectedBase": fixture.grant.inspected_base, "localRepository": fixture.grant.local_repository,
        "textPaths": ["hello.txt"], "secretPatterns": ["FIXTURE_SECRET"]
    });
    let evidence_root = tempfile::tempdir_in("/tmp").unwrap();
    fs::set_permissions(evidence_root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["intake", "published"] {
        let dir = evidence_root.path().join(name);
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let ocr = evidence_root.path().join("fake-ocr");
    let set_ocr = |script: &str| {
        fs::write(&ocr, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&ocr, fs::Permissions::from_mode(0o700)).unwrap();
    };
    set_ocr("exit 0");
    let mut png = vec![];
    {
        let mut encoder = png::Encoder::new(&mut png, 1, 1);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[0, 0, 0])
            .unwrap();
    }
    let png_digest = hex(Sha256::digest(&png).into());
    let body = json!({
        "version": 1, "runId": id, "implementationNode": "implement",
        "implementationOutputSha256": hex(digest_json(&producer_output).unwrap()),
        "reviewArtifacts": [{
            "name": "review.png", "mediaType": "image/png", "sha256": png_digest,
            "sizeBytes": png.len(), "contentBase64": STANDARD.encode(&png)
        }]
    });
    let input_path = evidence_root
        .path()
        .join("intake")
        .join(format!("{}.json", id.into_uuid()));
    let install = |input: &Value| {
        fs::write(&input_path, serde_json::to_vec(input).unwrap()).unwrap();
        fs::set_permissions(&input_path, fs::Permissions::from_mode(0o600)).unwrap();
    };
    if with_evidence {
        grant_file["reviewArtifactNames"] = json!(["review.png"]);
    }
    let grant_bytes = serde_json::to_vec(&grant_file).unwrap();
    let restore = || {
        fs::write(&path, &grant_bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    };
    restore();

    let credentials = Arc::new(Credentials);
    let remote = Arc::new(Mutex::new(Remote {
        base: fixture.grant.inspected_base.clone(),
        base_tree: git(
            &fixture.grant.local_repository,
            &["rev-parse", "HEAD^{tree}"],
        ),
        tree: String::new(),
        branch: format!(
            "autofactum/artifact-{}-{}",
            id.into_uuid().simple(),
            hex(Sha256::digest(b"pr").into())
        ),
        digest: String::new(),
        message: None,
        published_ref: false,
        pull: None,
        reads: 0,
        writes: vec![],
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let router = Router::new().fallback(github).with_state(remote.clone());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let new_harness = || {
        let harness = Harness {
            repository: db.clone(),
            reader: GithubRepositoryReader::new(credentials.clone()).unwrap(),
            intake: CredentialedGithubIssueIntake::new(
                credentials.clone(),
                db.clone(),
                "http://factory.invalid".into(),
            ),
            output: GovernedGithubOutput::new(
                Arc::new(HttpGithubWriteApi::with_base_url(url.clone()).unwrap()),
                credentials.clone(),
                db.clone(),
            ),
            exact_output: artifact_staging::GithubArtifactPrProvider::for_loopback_fixture(
                credentials.clone(),
                &url,
            )
            .unwrap(),
            openclaw: OpenClawA2aService::new(db.clone(), fixture.root.path().join("unused")),
            runner: ScriptRunnerClient::new("http://127.0.0.1:1".into()).unwrap(),
            candidate_provision: None,
        }
        .with_candidate_runner(
            &fixture.address,
            &fixture.root.path().join("candidate-token"),
        )
        .unwrap()
        .with_candidate_provision(fixture.root.path())
        .unwrap();
        if with_evidence {
            harness
                .with_candidate_evidence(
                    evidence_root.path(),
                    ocr.clone(),
                    evidence_root.path().into(),
                )
                .unwrap()
        } else {
            harness
        }
    };
    let harness = new_harness();
    let (_, binding) = harness
        .candidate_provision
        .as_ref()
        .unwrap()
        .grant(db, &run, &fixture.bundle, false)
        .await
        .unwrap()
        .unwrap();
    // Simulate the reservation normally written before the producer is dispatched.
    sqlx::query("INSERT INTO candidate_test_intakes VALUES ($1, 'implement', $2)")
        .bind(id.into_uuid())
        .bind(binding.as_slice())
        .execute(&pool)
        .await
        .unwrap();
    let advance = |h: Harness<HttpGithubWriteApi, Credentials>| {
        let bundle = &fixture.bundle;
        async move { h.advance_run(db.load_run(id).await.unwrap(), bundle).await }
    };
    if with_evidence {
        assert!(matches!(
            advance(new_harness()).await,
            Err(HarnessError::ArtifactIntakeDenied)
        ));
        let mut wrong = body.clone();
        wrong["implementationOutputSha256"] = json!(hex([0; 32]));
        install(&wrong);
        assert!(matches!(
            advance(new_harness()).await,
            Err(HarnessError::ArtifactIntakeDenied)
        ));
        wrong = body.clone();
        wrong["reviewArtifacts"][0]["name"] = json!("other.png");
        install(&wrong);
        assert!(matches!(
            advance(new_harness()).await,
            Err(HarnessError::ArtifactManifest(ArtifactError::PolicyDenied))
        ));
        install(&body);
        fs::set_permissions(&input_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            advance(new_harness()).await,
            Err(HarnessError::ArtifactIntakeDenied)
        ));
        install(&body);
        set_ocr("printf FIXTURE_SECRET");
        assert!(matches!(
            advance(new_harness()).await,
            Err(HarnessError::ArtifactManifest(
                ArtifactError::SecretDetected
            ))
        ));
        set_ocr("exit 1");
        assert!(matches!(
            advance(new_harness()).await,
            Err(HarnessError::ArtifactManifest(
                ArtifactError::ScannerUnavailable
            ))
        ));
        set_ocr("exit 0");
        assert_eq!(fixture.requests.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.status().await, NodeExecutionStatus::Pending);
    }
    assert!(advance(harness).await.unwrap()); // tests
    assert!(advance(new_harness()).await.unwrap()); // requests approval, no provider call
    assert!(!advance(new_harness()).await.unwrap()); // waiting
    let pending = db.list_pending_approvals().await.unwrap().pop().unwrap();
    assert_eq!(pending.policy, "manual");
    assert!(
        db.approve_node(id, "pr", &[0; 32], "reviewer")
            .await
            .is_err()
    );
    db.approve_node(id, "pr", &pending.action_sha256, "reviewer")
        .await
        .unwrap();
    let update = |digest: [u8; 32]| {
        sqlx::query("UPDATE approval_requests SET action_sha256 = $1 WHERE run_id = $2")
            .bind(digest.to_vec())
            .bind(id.into_uuid())
            .execute(&pool)
    };
    update([42; 32]).await.unwrap();
    assert!(matches!(
        advance(new_harness()).await,
        Err(HarnessError::Candidate(HandoffError::ApprovalMismatch))
    ));
    update(pending.action_sha256).await.unwrap();
    fs::remove_file(&path).unwrap();
    assert!(!advance(new_harness()).await.unwrap());
    restore();
    db.set_github_repositories(&[]).await.unwrap();
    assert!(matches!(
        advance(new_harness()).await,
        Err(HarnessError::ArtifactIntakeDenied)
    ));
    db.set_github_repositories(&[REPOSITORY.into()])
        .await
        .unwrap();

    let harness = new_harness();
    let (grant, _) = harness
        .candidate_provision
        .as_ref()
        .unwrap()
        .grant(db, &run, &fixture.bundle, false)
        .await
        .unwrap()
        .unwrap();
    let (candidate, _, _) = harness
        .run_or_recover_artifact_test(id, &grant, fixture.staging(), fixture.root.path())
        .await
        .unwrap();
    if with_evidence {
        let mut changed_png = vec![];
        {
            let mut encoder = png::Encoder::new(&mut changed_png, 1, 1);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(&[255, 255, 255])
                .unwrap();
        }
        let mut changed = body.clone();
        changed["reviewArtifacts"][0]["sha256"] = json!(hex(Sha256::digest(&changed_png).into()));
        changed["reviewArtifacts"][0]["sizeBytes"] = json!(changed_png.len());
        changed["reviewArtifacts"][0]["contentBase64"] = json!(STANDARD.encode(&changed_png));
        install(&changed);
        assert!(advance(new_harness()).await.is_err());
        install(&body);
    }
    {
        let mut remote = remote.lock().unwrap();
        assert_eq!(remote.reads, 0);
        assert!(remote.writes.is_empty());
        remote.tree = candidate.receipt().tree_sha().into();
        remote.digest = hex(pending.action_sha256);
    }
    assert!(matches!(
        advance(new_harness()).await,
        Err(HarnessError::Candidate(HandoffError::Unresolved))
    ));
    // Partial readback is not permission to send again, even on a new worker.
    let accepted = remote.lock().unwrap().pull.take().unwrap();
    assert!(matches!(
        advance(new_harness()).await,
        Err(HarnessError::Candidate(HandoffError::RemoteDrift))
    ));
    remote.lock().unwrap().pull = Some(accepted);
    if with_evidence {
        assert_eq!(
            fs::read_dir(evidence_root.path().join("published"))
                .unwrap()
                .count(),
            0
        );
    }
    let receipt_digest = || {
        sqlx::query_scalar::<_, Vec<u8>>(
            "SELECT record_sha256 FROM candidate_evidence_publications WHERE run_id = $1",
        )
        .bind(id.into_uuid())
        .fetch_optional(&pool)
    };
    assert_eq!(receipt_digest().await.unwrap(), None);
    assert!(advance(new_harness()).await.unwrap()); // read-only reconciliation
    if with_evidence {
        let published = evidence_root.path().join("published");
        let slot = published.join(hex(pending.action_sha256));
        let record = fs::read(slot.join("receipt.json")).unwrap();
        assert_eq!(
            receipt_digest().await.unwrap().unwrap(),
            Sha256::digest(record).as_slice()
        );
        let mut paths = vec![published];
        let mut found = 0;
        while let Some(dir) = paths.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    paths.push(entry.path());
                } else if entry.file_name().to_str() == Some(&png_digest) {
                    assert_eq!(fs::read(entry.path()).unwrap(), png);
                    found += 1;
                }
            }
        }
        assert_eq!(found, 1);
    } else {
        assert_eq!(receipt_digest().await.unwrap(), None);
    }
    assert!(advance(new_harness()).await.unwrap()); // completes Run
    assert_eq!(db.load_run(id).await.unwrap().status, RunStatus::Succeeded);
    let nodes = db.load_node_executions(id).await.unwrap();
    let implement = nodes
        .iter()
        .find(|node| node.node_id == "implement")
        .unwrap();
    assert_eq!(implement.output.as_ref(), Some(&producer_output));
    let pr = nodes.iter().find(|node| node.node_id == "pr").unwrap();
    assert_eq!(pr.output.as_ref().unwrap()["headSha"], HEAD);
    assert_eq!(fixture.requests.load(Ordering::SeqCst), 1);
    assert_eq!(
        remote.lock().unwrap().writes,
        [
            "/git/blobs",
            "/git/trees",
            "/git/commits",
            "/git/refs",
            "/pulls"
        ]
    );
    server.abort();
}
