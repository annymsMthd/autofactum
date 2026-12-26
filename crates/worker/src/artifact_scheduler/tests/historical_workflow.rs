use super::*;
use axum::http::{HeaderMap, StatusCode};
use std::{io::Write, process::Stdio};

const SOURCE: &str = "workflows/issue-to-pr.yaml";

fn historical_bundle() -> WorkflowBundle {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/historical-issue-to-pr");
    let yaml = fs::read_to_string(root.join(SOURCE)).unwrap();
    let workflow = serde_yaml::from_str(&yaml).unwrap();
    let files = WorkflowBundle::referenced_files(&workflow)
        .into_iter()
        .map(|file| {
            let content = fs::read_to_string(root.join(&file)).unwrap();
            (file, content)
        })
        .collect();
    WorkflowBundle::parse(
        &yaml,
        files,
        WorkflowSource {
            repository: "annymsMthd/autofactum-workflows".into(),
            commit: HISTORICAL_ISSUE_TO_PR_COMMIT.into(),
            path: SOURCE.into(),
        },
    )
    .unwrap()
}

#[test]
fn historical_docs_capability_is_narrow_and_bound_to_the_full_pin() {
    use validation_scope::Capability::{DocsV1, LegacyV1};
    let bundle = historical_bundle();
    assert!(bundle.workflow.metadata.annotations.is_empty());
    assert!(candidate_workflow(&bundle));
    let (producer, test) = route(&bundle).unwrap().unwrap();
    assert_eq!(
        (producer.id.as_str(), test.id.as_str()),
        ("implement", "test")
    );
    assert!(candidate_pr_node(&bundle, test).is_none());
    let pr = &bundle.workflow.spec.nodes[4];
    assert_eq!(pr.needs, ["implement", "test"]);
    assert!(pr.approval.is_none());
    let profile = CandidateProfile::Lightweight.identity();
    assert_eq!(
        validation_scope::Capability::default_grant(&bundle, false),
        DocsV1
    );
    assert!(DocsV1.preflight(&bundle, false, &profile, ["docs/change.md"]));
    assert!(!LegacyV1.preflight(&bundle, false, &profile, ["hello.txt"]));
    for path in [
        "hello.txt",
        "docs/.hidden.md",
        "docs/../guide.md",
        "docs/guide.txt",
        "crates/api/src/lib.rs",
        "crates/storage/migrations/0022.sql",
    ] {
        assert!(
            !DocsV1.preflight(&bundle, false, &profile, [path]),
            "{path}"
        );
        assert!(!DocsV1.covers(["docs/change.md", path]), "{path}");
    }
    for source in [
        WorkflowSource {
            commit: "a".repeat(40),
            ..bundle.source.clone()
        },
        WorkflowSource {
            repository: "fixture/workflows".into(),
            ..bundle.source.clone()
        },
        WorkflowSource {
            path: "workflows/unrelated.yaml".into(),
            ..bundle.source.clone()
        },
    ] {
        let mut other = bundle.clone();
        other.source = source;
        assert!(!candidate_workflow(&other));
        assert!(route(&other).unwrap().is_none());
        assert!(!DocsV1.preflight(&other, false, &profile, ["docs/change.md"]));
    }
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn historical_mixed_scope_fails_at_implementation_without_generation(pool: PgPool) {
    rehearse(pool, Case::MixedScope).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn historical_docs_pass_test_but_explicitly_fail_at_ungated_pr(pool: PgPool) {
    rehearse(pool, Case::MatchingRunner).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn historical_unavailable_runner_fails_before_implementation_dispatch(pool: PgPool) {
    rehearse(pool, Case::UnavailableRunner).await;
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn historical_wrong_runner_profile_fails_before_implementation_dispatch(pool: PgPool) {
    rehearse(pool, Case::WrongProfile).await;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    MixedScope,
    UnavailableRunner,
    WrongProfile,
    MatchingRunner,
}

async fn rehearse(pool: PgPool, case: Case) {
    let mut fixture = Fixture::setup(pool.clone(), None).await;
    fixture.bundle = historical_bundle();
    fixture.grant.blueprint_sha256 =
        digest_json(&serde_json::to_value(&fixture.bundle).unwrap()).unwrap();
    fixture.init_pending().await;
    let db = &fixture.database;
    db.save_automation_settings(&AutomationSettingsRecord {
        target_repository: REPOSITORY.into(),
        workflow_repository: fixture.bundle.source.repository.clone(),
        workflow_path: SOURCE.into(),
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
        fs::create_dir(root.join(name)).unwrap();
        fs::set_permissions(root.join(name), fs::Permissions::from_mode(0o700)).unwrap();
    }
    let id = fixture.grant.run_id;
    let run = db.load_run(id).await.unwrap();
    let hex = |bytes: [u8; 32]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let paths = if case == Case::MixedScope {
        vec![
            "docs/change.md",
            "crates/api/src/lib.rs",
            "crates/storage/migrations/0022.sql",
        ]
    } else {
        vec!["docs/change.md"]
    };
    // A historical operator grant has no validation field.
    let grant = json!({
        "runId": id,
        "profile": CandidateProfile::Lightweight.identity(),
        "runInputSha256": hex(run.input_sha256),
        "blueprintSha256": hex(fixture.grant.blueprint_sha256),
        "repository": REPOSITORY,
        "inspectedBase": fixture.grant.inspected_base,
        "localRepository": fixture.grant.local_repository,
        "textPaths": paths,
        "secretPatterns": ["FIXTURE_SECRET"]
    });
    let grant_path = root.join("grants").join(format!("{}.json", id.into_uuid()));
    fs::write(&grant_path, serde_json::to_vec(&grant).unwrap()).unwrap();
    fs::set_permissions(&grant_path, fs::Permissions::from_mode(0o600)).unwrap();

    let a2a_calls = Arc::new(std::sync::Mutex::new(Vec::new()));
    let identity_calls = Arc::new(AtomicUsize::new(0));
    let test_calls = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route("/a2a/v1", post({
            let calls = a2a_calls.clone();
            let identities = identity_calls.clone();
            move |Json(body): Json<Value>| {
                let calls = calls.clone();
                let identities = identities.clone();
                async move {
                    let msg = &body["params"]["message"];
                    let mid = msg["messageId"].as_str().unwrap();
                    let text = msg["parts"][0]["text"].as_str().unwrap();
                    let output = if text == "Reply with exactly OPENCLAW_READY. Do not use tools." {
                        "OPENCLAW_READY".into()
                    } else {
                        let node = mid.rsplit('-').next().unwrap();
                        calls.lock().unwrap().push(node.to_owned());
                        assert_eq!(text.starts_with("Trusted candidate context:"), node == "implement");
                        assert_eq!(identities.load(Ordering::SeqCst), usize::from(node == "implement"));
                        match node {
                            "investigate" => json!({"summary":"investigated","findings":["fixture"],"constraints":["fixture"],"acceptanceCriteria":["fixture"]}),
                            "plan" => {
                                assert!(text.contains("investigated"));
                                json!({"summary":"planned","steps":["fixture"],"affectedFiles":["docs/change.md"],"tests":["fixture"]})
                            }
                            "implement" => {
                                assert!(text.contains("planned"));
                                json!({"summary":"Document fixture","files":[{"path":"docs/change.md","changeType":"added","content":"# Fixture\n"}]})
                            }
                            _ => panic!("unexpected A2A node"),
                        }.to_string()
                    };
                    Json(json!({"jsonrpc":"2.0","id":mid,"result":{"task":{
                        "id":format!("task-{mid}"),"contextId":msg["contextId"].as_str().unwrap_or("probe"),
                        "status":{"state":"TASK_STATE_COMPLETED"},"artifacts":[{"parts":[{"text":output}]}]
                    }}}))
                }
            }
        }))
        .route("/execute-candidate", post({
            let calls = test_calls.clone();
            let identities = identity_calls.clone();
            move |Json(request): Json<CandidateRequest>| {
                let calls = calls.clone();
                let identities = identities.clone();
                async move {
                    assert_eq!(identities.load(Ordering::SeqCst), 2);
                    calls.fetch_add(1, Ordering::SeqCst);
                    assert_eq!(request.machine, "script.python");
                    // Only execute the checked-in, byte-for-byte pinned script
                    // in this disposable local service, never request-supplied code.
                    let validator = include_str!("../../../tests/fixtures/historical-issue-to-pr/scripts/validate-change-set.py");
                    assert_eq!(request.script, validator);
                    let source = serde_json::to_value(&request.source).unwrap();
                    assert!(source.as_array().unwrap().contains(&json!(SourceFile::new("docs/change.md".into(), b"# Fixture\n", false))));
                    let mut child = Command::new("python3")
                        .args(["-I", "-c", validator])
                        .stdin(Stdio::piped())
                        .stdout(Stdio::piped())
                        .spawn()
                        .unwrap();
                    child.stdin.take().unwrap().write_all(&serde_json::to_vec(&request.input).unwrap()).unwrap();
                    let result = child.wait_with_output().unwrap();
                    assert!(result.status.success());
                    Json(CandidateResponse {
                        profile: CandidateProfile::Lightweight.identity(),
                        request_sha256: request.digest().unwrap(),
                        runtime_sha256: "c".repeat(64),
                        source_sha256: request.source_digest().unwrap(),
                        output: serde_json::from_slice(&result.stdout).unwrap(),
                    })
                }
            }
        }).get({
            let calls = identity_calls.clone();
            move |headers: HeaderMap| async move {
                assert_eq!(headers["authorization"], format!("Bearer {}", "a".repeat(64)));
                calls.fetch_add(1, Ordering::SeqCst);
                let status = if case == Case::UnavailableRunner {
                    StatusCode::SERVICE_UNAVAILABLE
                } else {
                    StatusCode::OK
                };
                let profile = if case == Case::WrongProfile {
                    CandidateProfile::Build
                } else {
                    CandidateProfile::Lightweight
                };
                (status, Json(CandidateRunnerIdentity {
                    profile: profile.identity(),
                    runtime_sha256: "c".repeat(64),
                }))
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    fixture.address = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let harness = fixture.harness().with_candidate_provision(root).unwrap();
    harness
        .openclaw
        .configure(
            format!("{}/a2a/v1", fixture.address),
            "fixture".into(),
            "fixture-token".into(),
        )
        .await
        .unwrap();

    let advance = || async {
        harness
            .advance_run(db.load_run(id).await.unwrap(), &fixture.bundle)
            .await
    };
    assert!(advance().await.unwrap()); // investigate
    assert!(advance().await.unwrap()); // plan
    let failed = if case != Case::MatchingRunner {
        assert!(matches!(
            advance().await,
            Err(HarnessError::ValidationCapabilityMismatch)
        ));
        assert_eq!(*a2a_calls.lock().unwrap(), ["investigate", "plan"]);
        assert_eq!(
            identity_calls.load(Ordering::SeqCst),
            usize::from(case != Case::MixedScope)
        );
        assert_eq!(test_calls.load(Ordering::SeqCst), 0);
        assert!(
            db.load_candidate_test_receipt(id, "test")
                .await
                .unwrap()
                .is_none()
        );
        assert!(!advance().await.unwrap()); // durable failure prevents redispatch
        "implement"
    } else {
        assert!(advance().await.unwrap()); // implement
        assert!(advance().await.unwrap()); // test
        assert!(
            db.load_candidate_test_receipt(id, "test")
                .await
                .unwrap()
                .is_some()
        );
        assert!(matches!(
            advance().await,
            Err(HarnessError::HistoricalPublicationIncompatible)
        ));
        assert_eq!(
            *a2a_calls.lock().unwrap(),
            ["investigate", "plan", "implement"]
        );
        assert_eq!(identity_calls.load(Ordering::SeqCst), 2);
        assert_eq!(test_calls.load(Ordering::SeqCst), 1);
        "propose-pull-request"
    };
    assert_eq!(db.load_run(id).await.unwrap().status, RunStatus::Failed);
    let executions = db.load_node_executions(id).await.unwrap();
    let node = |id| executions.iter().find(|entry| entry.node_id == id).unwrap();
    assert_eq!(node(failed).status, NodeExecutionStatus::Failed);
    assert_eq!(node(failed).attempt, 0);
    let pr = node("propose-pull-request");
    assert_eq!(pr.attempt, 0);
    assert!(pr.output.is_none());
    assert_eq!(node("prepare-discord-approval").attempt, 0);
    assert_eq!(node("merge").attempt, 0);
    let error: String = sqlx::query_scalar(
        "SELECT payload->>'error' FROM run_events WHERE run_id = $1 AND kind = 'node.failed'
         AND payload->>'node_id' = $2",
    )
    .bind(id.into_uuid())
    .bind(failed)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        error,
        if case != Case::MatchingRunner {
            HarnessError::ValidationCapabilityMismatch
        } else {
            HarnessError::HistoricalPublicationIncompatible
        }
        .safe_message()
    );
    server.abort();
}
