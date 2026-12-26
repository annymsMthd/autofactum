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
