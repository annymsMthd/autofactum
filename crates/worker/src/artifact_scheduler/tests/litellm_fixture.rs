use super::*;
use axum::http::{HeaderMap, StatusCode};
use std::os::unix::fs::DirBuilderExt;

fn hex(bytes: [u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[derive(Clone, Copy)]
enum Case {
    Success,
    WrongDigest,
    WrongPath,
    StaleBase,
    InvalidSchema,
    Interrupted,
    MissingKey,
    Disabled,
    HttpStatus,
    InvalidEnvelope,
    InvalidPromptDetails,
    KnownPromptField,
    KnownUsageField,
    UnknownUsageField,
    InvalidArtifact,
}

async fn exercise(pool: PgPool, case: Case) {
    let mut fixture = Fixture::setup(pool.clone(), None).await;
    let mut definition = serde_json::to_value(&fixture.bundle).unwrap();
    let annotations = &mut definition["workflow"]["metadata"]["annotations"];
    annotations[DOCKER_REVIEW_ANNOTATION] = json!("v1");
    annotations[LITELLM_PRODUCER_ANNOTATION] = json!("v1");
    annotations["autofactum.dev/candidate-validation"] = json!("frontend-v1");
    definition["workflow"]["spec"]["nodes"][2]["approval"] = json!({"policy":"manual"});
    if matches!(case, Case::InvalidSchema) {
        definition["workflow"]["spec"]["nodes"][0]["output"]["schema"]["inline"] =
            json!({"type":"object","required":["requiredButAbsent"]});
    }
    fixture.bundle = serde_json::from_value(definition).unwrap();
    fixture.bundle.validate().unwrap();
    fixture.grant.blueprint_sha256 =
        digest_json(&serde_json::to_value(&fixture.bundle).unwrap()).unwrap();
    fs::create_dir_all(fixture.grant.local_repository.join("frontend")).unwrap();
    fs::write(
        fixture.grant.local_repository.join("frontend/fixture.txt"),
        "original\n",
    )
    .unwrap();
    git(&fixture.grant.local_repository, &["add", "."]);
    git(
        &fixture.grant.local_repository,
        &["commit", "-m", "pinned frontend fixture"],
    );
    fixture.grant.inspected_base = git(&fixture.grant.local_repository, &["rev-parse", "HEAD"]);
    fixture.init_pending().await;
    let db = &fixture.database;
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

    let root = fixture.root.path();
    let evidence = tempfile::tempdir_in("/tmp").unwrap();
    let slot = tempfile::tempdir_in("/tmp").unwrap();
    for directory in [root, evidence.path(), slot.path()] {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700)).unwrap();
    }
    for directory in [
        root.join("grants"),
        root.join("scratch"),
        evidence.path().join("intake"),
        evidence.path().join("published"),
    ] {
        fs::DirBuilder::new().mode(0o700).create(directory).unwrap();
    }
    // The worktree is deliberately different from the pinned Git object.
    fs::write(
        fixture.grant.local_repository.join("frontend/fixture.txt"),
        "uncommitted override\n",
    )
    .unwrap();
    let key = root.join("litellm-token");
    if !matches!(case, Case::MissingKey) {
        fs::write(&key, "mock-litellm-token").unwrap();
        fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let a2a_key = root.join("secrets/openclaw-a2a-token");
    fs::create_dir(a2a_key.parent().unwrap()).unwrap();
    fs::write(&a2a_key, "mock-a2a-token").unwrap();
    let id = fixture.grant.run_id;
    let run = db.load_run(id).await.unwrap();
    let grant_path = root.join("grants").join(format!("{}.json", id.into_uuid()));
    let mut grant = json!({
        "runId": id, "runInputSha256": hex(run.input_sha256),
        "blueprintSha256": hex(fixture.grant.blueprint_sha256), "repository": REPOSITORY,
        "inspectedBase": fixture.grant.inspected_base, "localRepository": fixture.grant.local_repository,
        "textPaths": ["frontend/fixture.txt"], "secretPatterns": ["FIXTURE_SECRET"],
        "validation": "frontend-v1",
        "reviewArtifactNames": ["review.png"],
        "dockerReview": {"slot": slot.path(), "grantId":Uuid::now_v7()}
    });
    let write_grant = |grant: &Value| {
        fs::write(&grant_path, serde_json::to_vec(grant).unwrap()).unwrap();
        fs::set_permissions(&grant_path, fs::Permissions::from_mode(0o600)).unwrap();
    };
    write_grant(&grant);

    let digest = hex(Sha256::digest(b"original\n").into());
    let base = fixture.grant.inspected_base.clone();
    let mut output = json!({
        "apiVersion": "autofactum.dev/implementation-artifact/v1alpha1",
        "repository": REPOSITORY, "baseSha": base,
        "changes": [{"kind":"patch","path":"frontend/fixture.txt","originalSha256":digest,
            "edits":[{"start":0,"end":8,"expected":"original","replacement":"tested"}]}]
    });
    match case {
        Case::WrongDigest => output["changes"][0]["originalSha256"] = json!("e".repeat(64)),
        Case::WrongPath => output["changes"][0]["path"] = json!("private.txt"),
        Case::StaleBase => output["baseSha"] = json!("e".repeat(40)),
        _ => {}
    }
    if matches!(case, Case::WrongDigest | Case::InvalidSchema) {
        output["changes"][0]["edits"][0]["replacement"] = json!("private peer details");
    }
    let lite_calls = Arc::new(AtomicUsize::new(0));
    let a2a_calls = Arc::new(AtomicUsize::new(0));
    let observed_lite = lite_calls.clone();
    let observed_a2a = a2a_calls.clone();
    let expected_output = output.clone();
    let app = Router::new()
        .route("/v1/chat/completions", post(move |header: HeaderMap, Json(request): Json<Value>| {
            observed_lite.fetch_add(1, Ordering::SeqCst);
            assert_eq!(header["authorization"], "Bearer mock-litellm-token");
            assert_eq!(request["model"], "fixed-alias");
            assert_eq!(request["stream"], false);
            let context: Value = serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
            assert_eq!(context["baseSha"], base);
            assert_eq!(context["source"], json!({"path":"frontend/fixture.txt","originalSha256":digest,"text":"original\n"}));
            assert_eq!(context["issue"], json!({"title":"","body":""}));
            for unwanted in ["mock-litellm-token", "mock-a2a-token", "textPaths", "testReceipt", "uncommitted override"] {
                assert!(!request.to_string().contains(unwanted));
            }
            let answer = if matches!(case, Case::InvalidArtifact) {
                "private peer details: not an artifact".into()
            } else {
                expected_output.to_string()
            };
            async move {
                if matches!(case, Case::HttpStatus) {
                    (StatusCode::BAD_GATEWAY, Json(json!({"error":"mock-litellm-token: private peer details"})))
                } else if matches!(case, Case::KnownUsageField | Case::UnknownUsageField) {
                    let field = if matches!(case, Case::KnownUsageField) { "server_tool_use" } else { "private peer field" };
                    (StatusCode::OK, Json(json!({
                        "choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"private peer details"}}],
                        "usage":{(field):{"private peer field":"mock-litellm-token"}}
                    })))
                } else if matches!(case, Case::KnownPromptField) {
                    (StatusCode::OK, Json(json!({
                        "choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"private peer details"}}],
                        "usage":{"prompt_tokens_details":{"cached_tokens_details":{"private peer field":"mock-litellm-token"}}}
                    })))
                } else if matches!(case, Case::InvalidPromptDetails) {
                    (StatusCode::OK, Json(json!({
                        "choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"private peer details"}}],
                        "usage":{"prompt_tokens_details":{"private peer field":"mock-litellm-token"}}
                    })))
                } else if matches!(case, Case::InvalidEnvelope) {
                    (StatusCode::OK, Json(json!({"choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":"private peer details","private peer field":"mock-litellm-token"}}]})))
                } else {
                    (StatusCode::OK, Json(json!({"choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":answer}}]})))
                }
            }
        }))
        .route("/a2a/v1", post(move || {
            observed_a2a.fetch_add(1, Ordering::SeqCst);
            async { StatusCode::INTERNAL_SERVER_ERROR }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let a2a_secret = root.join("secrets/openclaw-a2a-token");
    fs::create_dir_all(a2a_secret.parent().unwrap()).unwrap();
    fs::write(&a2a_secret, "pair-a2a-token").unwrap();
    db.save_model_provider_connection(
        "openclaw-a2a",
        &format!("{url}/a2a/v1"),
        "pair-a2a",
        &Sha256::digest(b"pair-a2a-token").into(),
    )
    .await
    .unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    db.save_model_provider_connection(
        "openclaw-a2a",
        &format!("{url}/a2a/v1"),
        "mock",
        &Sha256::digest(b"mock-a2a-token").into(),
    )
    .await
    .unwrap();

    let harness = fixture
        .harness()
        .with_candidate_provision(root)
        .unwrap()
        .with_candidate_evidence(evidence.path(), "/bin/false".into(), evidence.path().into())
        .unwrap();
    let harness = if matches!(case, Case::Disabled) {
        harness
    } else {
        harness
            .with_litellm_producer(
                &format!("{url}/v1/chat/completions"),
                "fixed-alias".into(),
                key,
                true,
            )
            .unwrap()
    };
    let advance = || async {
        harness
            .advance_run(db.load_run(id).await.unwrap(), &fixture.bundle)
            .await
    };
    assert!(matches!(
        advance().await,
        Err(HarnessError::ArtifactIntakeDenied)
    ));
    assert_eq!(lite_calls.load(Ordering::SeqCst), 0);
    grant["allowLitellm"] = json!(true);
    write_grant(&grant);
    if matches!(case, Case::Interrupted) {
        let (_, binding) = harness
            .candidate_provision
            .as_ref()
            .unwrap()
            .grant(db, &run, &fixture.bundle, true)
            .await
            .unwrap()
            .unwrap();
        db.reserve_candidate_test_intake(id, "implement", &binding)
            .await
            .unwrap();
        db.claim_candidate_test(id, "implement").await.unwrap();
        assert!(!advance().await.unwrap());
    } else if matches!(case, Case::Success) {
        let (left, right) = tokio::join!(advance(), advance());
        assert_ne!(left.unwrap(), right.unwrap());
        let pinned = inspect_artifact_test(db, id, &fixture.grant).await.unwrap();
        assert_eq!(
            pinned.implementation_output_sha256,
            digest_json(&output).unwrap()
        );
    } else {
        assert!(advance().await.is_err());
    }
    assert!(!advance().await.unwrap());
    assert_eq!(a2a_calls.load(Ordering::SeqCst), 0);
    let executions = db.load_node_executions(id).await.unwrap();
    let implement = executions
        .iter()
        .find(|entry| entry.node_id == "implement")
        .unwrap();
    assert_eq!(implement.attempt, 1);
    assert!(
        executions
            .iter()
            .filter(|entry| entry.node_id != "implement")
            .all(|entry| entry.status == NodeExecutionStatus::Pending && entry.attempt == 0)
    );
    assert!(
        db.load_candidate_test_receipt(id, "test")
            .await
            .unwrap()
            .is_none()
    );
    assert!(db.list_pending_approvals().await.unwrap().is_empty());
    match case {
        Case::Success => {
            assert_eq!(implement.status, NodeExecutionStatus::Succeeded);
            assert_eq!(implement.output.as_ref(), Some(&output));
            assert!(implement.runtime_sha256.is_some());
        }
        Case::Interrupted => assert_eq!(implement.status, NodeExecutionStatus::Running),
        _ => {
            assert_eq!(implement.status, NodeExecutionStatus::Failed);
            assert!(implement.output.is_none());
            let reason: String = sqlx::query_scalar(
                "SELECT payload->>'error' FROM run_events WHERE run_id = $1
                 AND kind = 'node.failed' AND payload->>'node_id' = 'implement'",
            )
            .bind(id.into_uuid())
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(
                reason,
                match case {
                    Case::WrongDigest | Case::WrongPath | Case::StaleBase =>
                        "LiteLLM producer candidate patch rejected",
                    Case::InvalidSchema => "LiteLLM producer workflow output schema rejected",
                    Case::InvalidArtifact => "LiteLLM producer artifact format rejected",
                    Case::KnownUsageField =>
                        "LiteLLM producer completion envelope rejected: usage_rejected_server_tool_use",
                    Case::UnknownUsageField =>
                        "LiteLLM producer completion envelope rejected: usage_unknown_field",
                    Case::KnownPromptField =>
                        "LiteLLM producer completion envelope rejected: prompt_details_rejected_cached_tokens_details",
                    Case::InvalidPromptDetails =>
                        "LiteLLM producer completion envelope rejected: prompt_details_unknown_field",
                    Case::InvalidEnvelope =>
                        "LiteLLM producer completion envelope rejected: message_unknown_field",
                    Case::HttpStatus => "LiteLLM producer HTTP response rejected",
                    Case::MissingKey => "LiteLLM producer credential unavailable",
                    Case::Disabled => "LiteLLM producer configuration rejected",
                    _ => unreachable!(),
                }
            );
            let events = format!("{:?}", db.load_events(id).await.unwrap());
            assert!(
                !events.contains("private peer details")
                    && !events.contains("private peer field")
                    && !events.contains("mock-litellm-token")
            );
        }
    }
    let expected_calls = usize::from(!matches!(
        case,
        Case::Interrupted | Case::Disabled | Case::MissingKey
    ));
    assert_eq!(lite_calls.load(Ordering::SeqCst), expected_calls);
    server.abort();
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_success(pool: PgPool) {
    exercise(pool, Case::Success).await;
}
#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_wrong_digest(pool: PgPool) {
    exercise(pool, Case::WrongDigest).await;
}
#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_wrong_path(pool: PgPool) {
    exercise(pool, Case::WrongPath).await;
}
#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_stale_base(pool: PgPool) {
    exercise(pool, Case::StaleBase).await;
}
#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_invalid_schema(pool: PgPool) {
    exercise(pool, Case::InvalidSchema).await;
}
#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_interrupted(pool: PgPool) {
    exercise(pool, Case::Interrupted).await;
}
#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_missing_key(pool: PgPool) {
    exercise(pool, Case::MissingKey).await;
}
#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_disabled(pool: PgPool) {
    exercise(pool, Case::Disabled).await;
}
#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_http_status(pool: PgPool) {
    exercise(pool, Case::HttpStatus).await;
}
#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_invalid_envelope(pool: PgPool) {
    exercise(pool, Case::InvalidEnvelope).await;
}
#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_invalid_artifact(pool: PgPool) {
    exercise(pool, Case::InvalidArtifact).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_invalid_prompt_details(pool: PgPool) {
    exercise(pool, Case::InvalidPromptDetails).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_known_prompt_field_redacts_value(pool: PgPool) {
    exercise(pool, Case::KnownPromptField).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_known_usage_field_redacts_value(pool: PgPool) {
    exercise(pool, Case::KnownUsageField).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_unknown_usage_field_redacts_key_and_value(pool: PgPool) {
    exercise(pool, Case::UnknownUsageField).await;
}

#[derive(Clone, Copy)]
enum PairCase {
    Success,
    StaleGrant,
    ExistingPath,
    RustDirectory,
    SqlDirectory,
    BlockedParent,
    MissingProvider,
    UnavailableValidator,
    StaleValidatorAssets,
    MissingSlot,
    InvalidSlot,
    ReadOnlySlot,
    OccupiedSlot,
    Interrupted,
    WrongOutput,
    MissingOutput,
    ExtraOutput,
    DuplicateOutput,
    WrongKind,
}

async fn exercise_create_pair(pool: PgPool, case: PairCase) {
    use axum::routing::get;

    const RUST_PATH: &str = "crates/storage/tests/receipt_shape.rs";
    const SQL_PATH: &str = "crates/storage/tests/fixtures/receipt_shape.sql";
    let mut fixture = Fixture::setup(pool.clone(), None).await;
    let source = fixture.grant.local_repository.clone();
    let tests = source.join("crates/storage/tests");
    if matches!(case, PairCase::BlockedParent) {
        fs::create_dir_all(source.join("crates/storage")).unwrap();
        std::os::unix::fs::symlink("elsewhere", &tests).unwrap();
    } else {
        fs::create_dir_all(tests.join("fixtures")).unwrap();
        fs::write(tests.join("fixtures/.gitkeep"), "").unwrap();
        if matches!(case, PairCase::ExistingPath) {
            fs::write(source.join(RUST_PATH), "already exists\n").unwrap();
        }
        let colliding_directory = match case {
            PairCase::RustDirectory => Some(RUST_PATH),
            PairCase::SqlDirectory => Some(SQL_PATH),
            _ => None,
        };
        if let Some(path) = colliding_directory {
            let directory = source.join(path);
            fs::create_dir(&directory).unwrap();
            fs::write(directory.join("tracked.txt"), "already exists\n").unwrap();
        }
    }
    git(&source, &["add", "."]);
    git(&source, &["commit", "-m", "pair base"]);
    fixture.grant.inspected_base = git(&source, &["rev-parse", "HEAD"]);
    fixture
        .bundle
        .workflow
        .metadata
        .annotations
        .insert(LITELLM_PRODUCER_ANNOTATION.into(), "create-pair-v1".into());
    fixture
        .bundle
        .workflow
        .metadata
        .annotations
        .insert(ISOLATED_DOCKER_ANNOTATION.into(), "v1".into());
    fixture.bundle.workflow.metadata.annotations.insert(
        "autofactum.dev/candidate-validation".into(),
        "rust-sql-v1".into(),
    );
    fixture
        .bundle
        .workflow
        .spec
        .nodes
        .iter_mut()
        .find(|node| node.id == "pr")
        .unwrap()
        .approval = Some(autofactum_workflow_schema::WorkflowApproval {
        policy: "manual".into(),
        required_approvals: 1,
        require_status_checks: false,
        allow_draft: false,
    });
    fixture.grant.profile = CandidateProfile::RustSql.identity();
    fixture.grant.validation = validation_scope::Capability::RustSqlV1;
    fixture.grant.blueprint_sha256 =
        digest_json(&serde_json::to_value(&fixture.bundle).unwrap()).unwrap();
    fixture.init_pending().await;
    let db = &fixture.database;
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

    let root = fixture.root.path();
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    for name in ["grants", "scratch"] {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(root.join(name))
            .unwrap();
    }
    let validation_slot = tempfile::tempdir_in("/tmp").unwrap();
    fs::set_permissions(validation_slot.path(), fs::Permissions::from_mode(0o700)).unwrap();
    if matches!(case, PairCase::InvalidSlot) {
        fs::set_permissions(validation_slot.path(), fs::Permissions::from_mode(0o755)).unwrap();
    }
    if matches!(case, PairCase::ReadOnlySlot) {
        fs::set_permissions(validation_slot.path(), fs::Permissions::from_mode(0o500)).unwrap();
    }
    if matches!(case, PairCase::OccupiedSlot) {
        fs::write(validation_slot.path().join("request.json"), "{}").unwrap();
    }
    let slot = if matches!(case, PairCase::MissingSlot) {
        validation_slot.path().join("missing")
    } else {
        validation_slot.path().to_path_buf()
    };
    if !matches!(case, PairCase::UnavailableValidator) {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(root.join("validations"))
            .unwrap();
        let grant_id = Uuid::now_v7();
        let assets = if matches!(case, PairCase::StaleValidatorAssets) {
            "0".repeat(64)
        } else {
            crate::offline_docker::rust_sql_validator_assets_sha256()
        };
        let readiness_root = tempfile::tempdir_in("/tmp").unwrap().keep();
        fs::set_permissions(&readiness_root, fs::Permissions::from_mode(0o700)).unwrap();
        let readiness = readiness_root.join("ready.json");
        fs::write(
            &readiness,
            serde_json::to_vec(&json!({
                "version": 1, "runId": fixture.grant.run_id, "grantId": grant_id,
                "assetsSha256": assets
            }))
            .unwrap(),
        )
        .unwrap();
        fs::set_permissions(&readiness, fs::Permissions::from_mode(0o600)).unwrap();
        let validation = json!({"slot": slot, "grantId": grant_id, "readiness": readiness});
        let validation_path = root
            .join("validations")
            .join(format!("{}.json", fixture.grant.run_id.into_uuid()));
        fs::write(&validation_path, serde_json::to_vec(&validation).unwrap()).unwrap();
        fs::set_permissions(&validation_path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let key = root.join("litellm-pair-token");
    fs::write(&key, "mock-pair-token").unwrap();
    fs::set_permissions(&key, fs::Permissions::from_mode(0o600)).unwrap();
    let id = fixture.grant.run_id;
    let run = db.load_run(id).await.unwrap();
    let mut grant = json!({
        "runId": id,
        "profile": CandidateProfile::RustSql.identity(),
        "runInputSha256": hex(run.input_sha256),
        "blueprintSha256": hex(fixture.grant.blueprint_sha256),
        "repository": REPOSITORY,
        "inspectedBase": fixture.grant.inspected_base,
        "localRepository": source,
        "textPaths": [RUST_PATH, SQL_PATH],
        "secretPatterns": ["PAIR_SECRET"],
        "validation": "rust-sql-v1",
        "allowLitellm": true
    });
    if matches!(case, PairCase::StaleGrant) {
        grant["blueprintSha256"] = json!("f".repeat(64));
    }
    let grant_path = root.join("grants").join(format!("{}.json", id.into_uuid()));
    fs::write(&grant_path, serde_json::to_vec(&grant).unwrap()).unwrap();
    fs::set_permissions(&grant_path, fs::Permissions::from_mode(0o600)).unwrap();

    let valid_changes = json!([
        {"kind":"add", "path":RUST_PATH, "content":"#[test]\nfn receipt_shape() {}\n"},
        {"kind":"add", "path":SQL_PATH, "content":"SELECT 1;\n"}
    ]);
    let changes = match case {
        PairCase::WrongOutput => json!([
            {"kind":"add", "path":RUST_PATH, "content":"#[test]\nfn receipt_shape() {}\n"},
            {"kind":"add", "path":"crates/storage/tests/other.sql", "content":"SELECT 1;\n"}
        ]),
        PairCase::MissingOutput => json!([valid_changes[0].clone()]),
        PairCase::ExtraOutput => json!([valid_changes[0].clone(), valid_changes[1].clone(),
            {"kind":"add", "path":"extra.rs", "content":"fn extra() {}\n"}]),
        PairCase::DuplicateOutput => json!([valid_changes[0].clone(), valid_changes[0].clone()]),
        PairCase::WrongKind => json!([
            {"kind":"replace", "path":RUST_PATH, "content":"#[test]\nfn receipt_shape() {}\n"},
            valid_changes[1].clone()
        ]),
        _ => valid_changes,
    };
    let output = json!({
        "apiVersion": "autofactum.dev/implementation-artifact/v1alpha1",
        "repository": REPOSITORY,
        "baseSha": fixture.grant.inspected_base,
        "changes": changes
    });
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let a2a_calls = Arc::new(AtomicUsize::new(0));
    let observed_a2a = a2a_calls.clone();
    let request_digest = Arc::new(std::sync::Mutex::new(None::<[u8; 32]>));
    let observed_digest = request_digest.clone();
    let expected = output.clone();
    let identity = CandidateProfile::RustSql.identity();
    let app = Router::new()
        .route(
            "/execute-candidate",
            get(move || {
                let identity = identity.clone();
                async move {
                    Json(CandidateRunnerIdentity {
                        profile: identity,
                        runtime_sha256: "c".repeat(64),
                    })
                }
            }),
        )
        .route(
            "/v1/chat/completions",
            post(move |headers: HeaderMap, Json(request): Json<Value>| {
                observed.fetch_add(1, Ordering::SeqCst);
                *observed_digest.lock().unwrap() = Some(Sha256::digest(serde_json::to_vec(&request).unwrap()).into());
                assert_eq!(headers["authorization"], "Bearer mock-pair-token");
                let context: Value = serde_json::from_str(
                    request["messages"][1]["content"].as_str().unwrap(),
                )
                .unwrap();
                assert_eq!(context["paths"], json!([SQL_PATH, RUST_PATH]));
                assert!(context.get("source").is_none());
                assert!(!request.to_string().contains("already exists"));
                let expected = expected.clone();
                async move {
                    (StatusCode::OK, Json(json!({
                        "choices":[{"index":0,"finish_reason":"stop","message":{"role":"assistant","content":expected.to_string()}}]
                    })))
                }
            }),
        )
        .route("/a2a/v1", post(move || {
            observed_a2a.fetch_add(1, Ordering::SeqCst);
            async { StatusCode::INTERNAL_SERVER_ERROR }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let a2a_token = "mock-a2a-token";
    fs::create_dir(root.join("secrets")).unwrap();
    let a2a_token_path = root.join("secrets/openclaw-a2a-token");
    fs::write(&a2a_token_path, a2a_token).unwrap();
    fs::set_permissions(a2a_token_path, fs::Permissions::from_mode(0o600)).unwrap();
    db.save_model_provider_connection(
        "openclaw-a2a",
        &format!("{url}/a2a/v1"),
        "fixture",
        &Sha256::digest(a2a_token).into(),
    )
    .await
    .unwrap();
    let runner_url = if matches!(case, PairCase::UnavailableValidator) {
        "http://127.0.0.1:1".into()
    } else {
        url.clone()
    };
    let mut harness = Harness::new(
        fixture.database.clone(),
        root,
        "http://factory.invalid".into(),
        "http://127.0.0.1:1".into(),
    )
    .unwrap()
    .with_candidate_runner(&runner_url, &root.join("candidate-token"))
    .unwrap()
    .with_candidate_provision(root)
    .unwrap();
    if !matches!(case, PairCase::MissingProvider) {
        harness = harness
            .with_litellm_producer(
                &format!("{url}/v1/chat/completions"),
                "fixed-alias".into(),
                key,
                true,
            )
            .unwrap();
    }
    if matches!(case, PairCase::Interrupted) {
        let (_, binding) = harness
            .candidate_provision
            .as_ref()
            .unwrap()
            .grant(db, &run, &fixture.bundle, true)
            .await
            .unwrap()
            .unwrap();
        db.reserve_candidate_test_intake(id, "implement", &binding)
            .await
            .unwrap();
        db.claim_candidate_test(id, "implement").await.unwrap();
        // Losing the slot after the claim must not re-admit, retry, or fail it.
        fs::set_permissions(validation_slot.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!harness.advance_run(run, &fixture.bundle).await.unwrap());
        let implement = db
            .load_node_executions(id)
            .await
            .unwrap()
            .into_iter()
            .find(|node| node.node_id == "implement")
            .unwrap();
        assert_eq!(implement.status, NodeExecutionStatus::Running);
    } else {
        let result = harness.advance_run(run.clone(), &fixture.bundle).await;
        if matches!(case, PairCase::Success) {
            assert!(result.unwrap());
            let implement = db
                .load_node_executions(id)
                .await
                .unwrap()
                .into_iter()
                .find(|node| node.node_id == "implement")
                .unwrap();
            assert_eq!(implement.status, NodeExecutionStatus::Succeeded);
            assert_eq!(implement.output.as_ref(), Some(&output));
            let (mut grant, _) = harness
                .candidate_provision
                .as_ref()
                .unwrap()
                .grant(db, &run, &fixture.bundle, false)
                .await
                .unwrap()
                .unwrap();
            let mut ordinary = fixture.bundle.clone();
            ordinary
                .workflow
                .metadata
                .annotations
                .remove(LITELLM_PRODUCER_ANNOTATION);
            grant.litellm_paths.clear();
            assert!(matches!(
                prepare_candidate(&grant, &ordinary, decode_manifest(&output).unwrap(), vec![])
                    .await,
                Err(HarnessError::ArtifactIntakeDenied)
            ));
            let body_sha = request_digest
                .lock()
                .unwrap()
                .expect("provider request digest");
            let mut provenance = Sha256::new();
            provenance.update(b"autofactum/litellm-producer/v1\0");
            provenance.update(format!("{url}/v1/chat/completions").as_bytes());
            provenance.update([0]);
            provenance.update(body_sha);
            assert_eq!(implement.runtime_sha256, Some(provenance.finalize().into()));
        } else if matches!(
            case,
            PairCase::UnavailableValidator
                | PairCase::StaleValidatorAssets
                | PairCase::MissingSlot
                | PairCase::InvalidSlot
                | PairCase::ReadOnlySlot
                | PairCase::OccupiedSlot
        ) {
            assert!(matches!(
                result,
                Err(HarnessError::ValidationCapabilityMismatch)
            ));
            let implement = db
                .load_node_executions(id)
                .await
                .unwrap()
                .into_iter()
                .find(|node| node.node_id == "implement")
                .unwrap();
            assert_eq!(implement.status, NodeExecutionStatus::Failed);
            assert_eq!(implement.attempt, 0);
        } else {
            assert!(result.is_err(), "case unexpectedly succeeded");
        }
    }
    let expected_calls = usize::from(matches!(
        case,
        PairCase::Success
            | PairCase::WrongOutput
            | PairCase::MissingOutput
            | PairCase::ExtraOutput
            | PairCase::DuplicateOutput
            | PairCase::WrongKind
    ));
    assert_eq!(calls.load(Ordering::SeqCst), expected_calls);
    assert_eq!(a2a_calls.load(Ordering::SeqCst), 0);
    server.abort();
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_success(pool: PgPool) {
    exercise_create_pair(pool, PairCase::Success).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_stale_grant_zero_dispatch(pool: PgPool) {
    exercise_create_pair(pool, PairCase::StaleGrant).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_existing_path_zero_dispatch(pool: PgPool) {
    exercise_create_pair(pool, PairCase::ExistingPath).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_rust_directory_zero_dispatch(pool: PgPool) {
    exercise_create_pair(pool, PairCase::RustDirectory).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_sql_directory_zero_dispatch(pool: PgPool) {
    exercise_create_pair(pool, PairCase::SqlDirectory).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_blocked_parent_zero_dispatch(pool: PgPool) {
    exercise_create_pair(pool, PairCase::BlockedParent).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_missing_provider_zero_dispatch(pool: PgPool) {
    exercise_create_pair(pool, PairCase::MissingProvider).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_unavailable_validator_zero_dispatch(pool: PgPool) {
    exercise_create_pair(pool, PairCase::UnavailableValidator).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_stale_validator_assets_zero_dispatch(pool: PgPool) {
    exercise_create_pair(pool, PairCase::StaleValidatorAssets).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_missing_slot_zero_dispatch(pool: PgPool) {
    exercise_create_pair(pool, PairCase::MissingSlot).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_invalid_slot_zero_dispatch(pool: PgPool) {
    exercise_create_pair(pool, PairCase::InvalidSlot).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_read_only_slot_zero_dispatch(pool: PgPool) {
    exercise_create_pair(pool, PairCase::ReadOnlySlot).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_occupied_slot_zero_dispatch(pool: PgPool) {
    exercise_create_pair(pool, PairCase::OccupiedSlot).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_interrupted_is_not_retried(pool: PgPool) {
    exercise_create_pair(pool, PairCase::Interrupted).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_wrong_output_fails_closed(pool: PgPool) {
    exercise_create_pair(pool, PairCase::WrongOutput).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_missing_output_fails_closed(pool: PgPool) {
    exercise_create_pair(pool, PairCase::MissingOutput).await;
}
#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_extra_output_fails_closed(pool: PgPool) {
    exercise_create_pair(pool, PairCase::ExtraOutput).await;
}
#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_duplicate_output_fails_closed(pool: PgPool) {
    exercise_create_pair(pool, PairCase::DuplicateOutput).await;
}
#[sqlx::test(migrations = "../storage/migrations")]
async fn litellm_create_pair_wrong_kind_fails_closed(pool: PgPool) {
    exercise_create_pair(pool, PairCase::WrongKind).await;
}
