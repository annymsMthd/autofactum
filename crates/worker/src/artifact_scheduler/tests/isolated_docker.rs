use super::*;
use crate::offline_docker::*;
use offline::{IsolatedDockerTest, reconcile_isolated_docker_test};
use std::{
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
};

pub(super) struct Trial {
    pub(super) fixture: Fixture,
    pub(super) slot: PathBuf,
    _slot_root: tempfile::TempDir,
    pub(super) grant_id: uuid::Uuid,
    profile: OfflineDockerProfile,
    pub(super) candidate: VerifiedCandidate,
    grant: OfflineDockerGrant,
    pub(super) source_grant: Option<PathBuf>,
    evidence: Option<tempfile::TempDir>,
}

impl Trial {
    async fn new(pool: PgPool, profile: OfflineDockerProfile) -> Self {
        Self::prepare(pool, profile, false).await
    }

    async fn prepare(pool: PgPool, profile: OfflineDockerProfile, binary: bool) -> Self {
        Self::prepare_mode(pool, profile, binary, false).await
    }

    pub(super) async fn prepare_publication(pool: PgPool, profile: OfflineDockerProfile) -> Self {
        Self::prepare_mode(pool, profile, true, true).await
    }

    async fn prepare_mode(
        pool: PgPool,
        profile: OfflineDockerProfile,
        binary: bool,
        publication: bool,
    ) -> Self {
        let mut fixture = Fixture::new(pool).await;
        if publication {
            let pr = fixture
                .bundle
                .workflow
                .spec
                .nodes
                .iter_mut()
                .find(|node| node.id == "pr")
                .unwrap();
            pr.approval = Some(autofactum_workflow_schema::WorkflowApproval {
                policy: "manual".into(),
                required_approvals: 1,
                require_status_checks: false,
                allow_draft: false,
            });
        } else {
            fixture.bundle.workflow.spec.nodes.retain(|n| n.id != "pr");
        }
        fixture
            .bundle
            .workflow
            .metadata
            .annotations
            .insert(ISOLATED_DOCKER_ANNOTATION.into(), "v1".into());
        fixture.grant.blueprint_sha256 =
            digest_json(&serde_json::to_value(&fixture.bundle).unwrap()).unwrap();
        fixture.grant.validation = super::super::validation_scope::Capability::FrontendV1;
        let source = &fixture.grant.local_repository;
        let mixed = profile == OfflineDockerProfile::RustSql;
        if mixed {
            fixture.bundle.workflow.metadata.annotations.insert(
                "autofactum.dev/candidate-validation".into(),
                "rust-sql-v1".into(),
            );
            fixture.grant.blueprint_sha256 =
                digest_json(&serde_json::to_value(&fixture.bundle).unwrap()).unwrap();
            fixture.grant.validation = validation_scope::Capability::RustSqlV1;
            fixture.grant.profile = autofactum_script_runner::CandidateProfile::RustSql.identity();
            let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            git(
                source,
                &[
                    "fetch",
                    "--no-tags",
                    repo.to_str().unwrap(),
                    "4910ca7c63a2e4b2ba7b5024140904d88e791a86",
                ],
            );
            git(source, &["checkout", "--detach", "FETCH_HEAD"]);
        } else {
            let archive = Command::new("git")
                .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
                .args([
                    "archive",
                    "363cf792425939954cd24e9c0a50b1823045a430",
                    "frontend",
                ])
                .output()
                .unwrap();
            assert!(archive.status.success());
            let mut tar = Command::new("/usr/bin/tar")
                .current_dir(source)
                .args(["-xf", "-"])
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            tar.stdin
                .take()
                .unwrap()
                .write_all(&archive.stdout)
                .unwrap();
            assert!(tar.wait().unwrap().success());
            git(source, &["add", "."]);
            git(source, &["commit", "-m", "pinned frontend"]);
        }
        fixture.grant.inspected_base = git(source, &["rev-parse", "HEAD"]);
        fixture.init_pending().await;
        let evidence = (profile == OfflineDockerProfile::BrowserEvidence).then(|| {
            let dir = tempfile::tempdir_in("/tmp").unwrap();
            fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
            for child in ["evidence", "evidence/intake", "evidence/published"] {
                fs::DirBuilder::new()
                    .mode(0o700)
                    .create(dir.path().join(child))
                    .unwrap();
            }
            let ocr = dir.path().join("ocr");
            fs::write(&ocr, "#!/bin/sh\nread -r magic && [ \"$magic\" = P6 ]\n").unwrap();
            fs::set_permissions(ocr, fs::Permissions::from_mode(0o700)).unwrap();
            dir
        });
        let source_grant = if binary {
            Some(Self::provision_binary(&fixture, evidence.as_ref().map(|d| d.path())).await)
        } else {
            None
        };
        fixture
            .complete_fixture_producer(json!({
                "apiVersion": "autofactum.dev/implementation-artifact/v1alpha1",
                "repository": REPOSITORY,
                "baseSha": fixture.grant.inspected_base,
                "changes": if mixed { json!([
                    {"kind":"add", "path": "crates/domain/src/bin/mixed_validation_rehearsal.rs",
                     "content": "fn main() {}\n"},
                    {"kind":"replace", "path": "crates/storage/migrations/0022_default_factory_ownership.sql",
                     "content": format!("{}\nCOMMENT ON FUNCTION autofactum_default_factory_id() IS 'Disposable mixed validation fixture';\n",
                        fs::read_to_string(source.join("crates/storage/migrations/0022_default_factory_ownership.sql")).unwrap())}
                ]) } else { json!([{"kind":"add", "path":"frontend/src/docker-preflight-fixture.ts",
                             "content":"export const dockerPreflightFixture = true;\n"}]) }
            }))
            .await;

        let run_id = fixture.grant.run_id;
        let PinnedTest {
            bundle,
            producer_id,
            manifest,
            ..
        } = inspect_artifact_test(&fixture.database, run_id, &fixture.grant)
            .await
            .unwrap();
        let prepared = prepare_candidate(&fixture.grant, &bundle, manifest, vec![])
            .await
            .unwrap();
        let candidate = stage_candidate(
            fixture.staging(),
            run_id,
            &fixture.grant,
            &producer_id,
            prepared,
            false,
        )
        .await
        .unwrap();
        let slot_root = tempfile::tempdir_in("/tmp").unwrap();
        fs::set_permissions(slot_root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let slot = slot_root.path().join("docker-slot");
        fs::create_dir(&slot).unwrap();
        fs::set_permissions(&slot, fs::Permissions::from_mode(0o700)).unwrap();
        let grant_id = uuid::Uuid::now_v7();
        let grant = OfflineDockerGrant::describe(
            &candidate,
            OfflineDockerTask {
                grant_id,
                blueprint_sha256: &fixture
                    .grant
                    .blueprint_sha256
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>(),
                test_node: "test",
                profile,
            },
        )
        .unwrap();
        if publication && mixed {
            let validations = fixture.root.path().join("validations");
            fs::DirBuilder::new()
                .mode(0o700)
                .create(&validations)
                .unwrap();
            let file = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(validations.join(format!("{}.json", fixture.grant.run_id.into_uuid())))
                .unwrap();
            serde_json::to_writer(&file, &json!({"slot": slot, "grantId": grant_id})).unwrap();
            file.sync_all().unwrap();
        }
        Self {
            fixture,
            slot,
            _slot_root: slot_root,
            grant_id,
            profile,
            candidate,
            grant,
            source_grant,
            evidence,
        }
    }

    pub(super) fn record(&self, name: &str, body: &impl Serialize) {
        let file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(self.slot.join(name))
            .unwrap();
        serde_json::to_writer(&file, body).unwrap();
        file.sync_all().unwrap();
        fs::File::open(&self.slot).unwrap().sync_all().unwrap();
    }

    async fn reconcile_with(
        &self,
        config: IsolatedDockerTest<'_>,
    ) -> Result<OfflineDockerState, HarnessError> {
        // No Lightweight runner is configured for this path.
        reconcile_isolated_docker_test(
            &self.fixture.database,
            &self.fixture.grant,
            self.fixture.staging(),
            config,
        )
        .await
        .map(|outcome| outcome.state)
    }

    async fn reconcile(&self) -> Result<OfflineDockerState, HarnessError> {
        self.reconcile_with(IsolatedDockerTest {
            slot: &self.slot,
            grant_id: self.grant_id,
            profile: self.profile,
            source_grant: None,
            verify_only: false,
        })
        .await
    }

    pub(super) async fn receipt(&self) -> Option<Value> {
        self.fixture
            .database
            .load_candidate_test_receipt(self.fixture.grant.run_id, "test")
            .await
            .unwrap()
    }

    async fn assert_pending(&self) {
        assert_eq!(self.fixture.status().await, NodeExecutionStatus::Pending);
        assert!(self.receipt().await.is_none());
        assert_eq!(self.fixture.requests.load(Ordering::SeqCst), 0);
    }
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn artifact_scheduler_isolated_docker_fails_closed(pool: PgPool) {
    let trial = Trial::new(pool.clone(), OfflineDockerProfile::Build).await;
    assert!(trial.reconcile().await.is_err());
    assert!(!trial.slot.join("request.json").exists());
    trial.assert_pending().await;
    trial.record("grant.json", &trial.grant);
    assert!(
        trial
            .reconcile_with(IsolatedDockerTest {
                slot: &trial.slot,
                grant_id: trial.grant_id,
                profile: OfflineDockerProfile::Browser,
                source_grant: None,
                verify_only: false,
            })
            .await
            .is_err()
    );
    assert!(!trial.slot.join("request.json").exists());
    assert_eq!(
        trial.reconcile().await.unwrap(),
        OfflineDockerState::AwaitingOperator
    );
    trial.record("claimed.json", &trial.grant);
    let claim = fs::read(trial.slot.join("claimed.json")).unwrap();
    for _ in 0..2 {
        assert_eq!(
            trial.reconcile().await.unwrap(),
            OfflineDockerState::Claimed
        );
        trial.assert_pending().await;
    }
    assert_eq!(fs::read(trial.slot.join("claimed.json")).unwrap(), claim);

    let passing = fixture_passed_result(&trial.grant);
    for (field, value) in [
        ("/request/grantId", json!(uuid::Uuid::now_v7())),
        ("/evidence/receiptSha256", json!("0".repeat(64))),
        ("/evidence/profile/policySha256", json!("0".repeat(64))),
        ("/evidence/build/commandSha256", json!("0".repeat(64))),
    ] {
        let mut wrong = passing.clone();
        *wrong.pointer_mut(field).unwrap() = value;
        trial.record("result.json", &wrong);
        assert!(trial.reconcile().await.is_err(), "{field}");
        trial.assert_pending().await;
        fs::remove_file(trial.slot.join("result.json")).unwrap();
    }
    trial.record("result.json", &passing);
    assert_eq!(trial.reconcile().await.unwrap(), OfflineDockerState::Passed);
    assert_eq!(trial.fixture.status().await, NodeExecutionStatus::Succeeded);
    let receipt = trial.receipt().await.unwrap();
    assert_eq!(trial.reconcile().await.unwrap(), OfflineDockerState::Passed);
    assert_eq!(trial.receipt().await.unwrap(), receipt);
    assert!(
        trial.fixture.execute().await.is_err(),
        "not a Lightweight receipt"
    );

    for name in [
        "grant.json",
        "receipt.json",
        "claimed.json",
        "result.json",
        "request.json",
    ] {
        let original = trial.slot.join(name);
        let withheld = trial.slot.join("withheld");
        fs::rename(&original, &withheld).unwrap();
        assert!(trial.reconcile().await.is_err(), "{name}");
        assert!(!original.exists(), "{name} was unexpectedly recreated");
        fs::rename(&withheld, &original).unwrap();
    }
    let mut wrong = receipt.clone();
    wrong["handoff"]["resultSha256"] = json!("0".repeat(64));
    sqlx::query("UPDATE candidate_test_receipts SET receipt = $1")
        .bind(wrong)
        .execute(&pool)
        .await
        .unwrap();
    assert!(trial.reconcile().await.is_err());
    sqlx::query("UPDATE candidate_test_receipts SET receipt = $1")
        .bind(receipt)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(trial.reconcile().await.unwrap(), OfflineDockerState::Passed);
    trial.fixture.policy.0.store(false, Ordering::SeqCst);
    assert!(
        trial.reconcile().await.is_err(),
        "current candidate policy changed"
    );
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn artifact_scheduler_isolated_docker_holds_interrupted_sql_claim(pool: PgPool) {
    let trial = Trial::new(pool, OfflineDockerProfile::Build).await;
    trial.record("grant.json", &trial.grant);
    assert_eq!(
        trial.reconcile().await.unwrap(),
        OfflineDockerState::AwaitingOperator
    );
    trial.record("claimed.json", &trial.grant);
    trial.record("result.json", &fixture_passed_result(&trial.grant));
    // Model a crash after filesystem receipt creation and before SQL commit.
    assert_eq!(
        OfflineDockerScheduler::open(&trial.slot)
            .unwrap()
            .reconcile(
                &trial.candidate,
                OfflineDockerTask {
                    grant_id: trial.grant_id,
                    blueprint_sha256: &trial
                        .fixture
                        .grant
                        .blueprint_sha256
                        .iter()
                        .map(|b| format!("{b:02x}"))
                        .collect::<String>(),
                    test_node: "test",
                    profile: trial.profile,
                },
            )
            .unwrap(),
        OfflineDockerState::Passed,
    );
    trial
        .fixture
        .database
        .claim_candidate_test(trial.fixture.grant.run_id, "test")
        .await
        .unwrap();
    assert!(trial.reconcile().await.is_err());
    assert_eq!(trial.fixture.status().await, NodeExecutionStatus::Running);
    assert!(trial.receipt().await.is_none());
}

#[sqlx::test(migrations = "../storage/migrations")]
#[ignore = "requires disposable PostgreSQL and operator-owned pinned Docker/Node/cache fixtures"]
async fn artifact_scheduler_isolated_docker_real(pool: PgPool) {
    for profile in [OfflineDockerProfile::Build, OfflineDockerProfile::Browser] {
        let trial = Trial::new(pool.clone(), profile).await;
        trial.record("grant.json", &trial.grant);
        assert_eq!(
            trial.reconcile().await.unwrap(),
            OfflineDockerState::AwaitingOperator
        );
        trial.assert_pending().await;

        trial.run_real_operator();
        assert_eq!(trial.reconcile().await.unwrap(), OfflineDockerState::Passed);
        let receipt = trial.receipt().await.unwrap();
        assert_eq!(trial.fixture.status().await, NodeExecutionStatus::Succeeded);
        assert_eq!(trial.reconcile().await.unwrap(), OfflineDockerState::Passed);
        assert_eq!(trial.receipt().await.unwrap(), receipt);
        assert_eq!(trial.fixture.requests.load(Ordering::SeqCst), 0);
    }
}

impl Trial {
    fn run_real_operator(&self) {
        // Act as the external operator; the scheduler has no Docker client.
        let out = Command::new("/usr/bin/python3")
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../scripts/run-offline-candidate-docker.py"),
            )
            .arg("--slot")
            .arg(&self.slot)
            .arg("--receipt")
            .arg(
                self.candidate
                    .git_dir()
                    .parent()
                    .unwrap()
                    .join("receipt.json"),
            )
            .arg("--node-distribution")
            .arg(std::env::var_os("AUTOFACTUM_PREFLIGHT_NODE").unwrap())
            .arg("--cache-seed")
            .arg(std::env::var_os("AUTOFACTUM_PREFLIGHT_CACHE").unwrap())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{:?}: {}",
            self.profile,
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.is_empty());
    }

    async fn provision_binary(fixture: &Fixture, evidence: Option<&Path>) -> PathBuf {
        let database = &fixture.database;
        let id = fixture.grant.run_id;
        let run = database.load_run(id).await.unwrap();
        let root = fixture.root.path();
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["grants", "scratch"] {
            fs::DirBuilder::new()
                .mode(0o700)
                .create(root.join(name))
                .unwrap();
        }
        database
            .save_automation_settings(&AutomationSettingsRecord {
                target_repository: REPOSITORY.into(),
                workflow_repository: fixture.bundle.source.repository.clone(),
                workflow_path: fixture.bundle.source.path.clone(),
                workflow_ref: "fixture".into(),
                approval_scope: None,
            })
            .await
            .unwrap();
        database
            .save_github_app_connection(1, "fixture", &[0; 32])
            .await
            .unwrap();
        database.set_github_installation(1).await.unwrap();
        database
            .set_github_repositories(&[REPOSITORY.into()])
            .await
            .unwrap();
        let path = root.join("grants").join(format!("{}.json", id.into_uuid()));
        let file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
            .unwrap();
        let hex = |bytes: [u8; 32]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let mut grant = json!({
            "runId": id, "runInputSha256": hex(run.input_sha256),
            "blueprintSha256": hex(fixture.grant.blueprint_sha256), "repository": REPOSITORY,
            "inspectedBase": fixture.grant.inspected_base,
            "localRepository": fixture.grant.local_repository,
            "textPaths": ["frontend/src/docker-preflight-fixture.ts"],
            "secretPatterns": ["FIXTURE_SECRET"]
        });
        if fixture.grant.validation == validation_scope::Capability::RustSqlV1 {
            grant["validation"] = json!("rust-sql-v1");
            grant["profile"] = json!(fixture.grant.profile);
            grant["textPaths"] = json!([
                "crates/domain/src/bin/mixed_validation_rehearsal.rs",
                "crates/storage/migrations/0022_default_factory_ownership.sql"
            ]);
        }
        let mut provision = CandidateProvision::open(root).unwrap();
        if let Some(dir) = evidence {
            grant["reviewArtifactNames"] = json!(["review.png"]);
            provision
                .configure_evidence(&dir.join("evidence"), dir.join("ocr"), dir.into())
                .unwrap();
        }
        serde_json::to_writer(&file, &grant).unwrap();
        file.sync_all().unwrap();
        let (_, binding) = provision
            .grant(database, &run, &fixture.bundle, false)
            .await
            .unwrap()
            .unwrap();
        database
            .reserve_candidate_test_intake(id, "implement", &binding)
            .await
            .unwrap();
        // Even with a valid private grant, the ordinary worker must not
        // dispatch this blueprint to a Lightweight runner.
        assert!(
            !fixture
                .harness()
                .with_candidate_provision(root)
                .unwrap()
                .advance_run(run, &fixture.bundle)
                .await
                .unwrap()
        );
        path
    }

    pub(super) async fn coordinate(
        &self,
        pool: &PgPool,
        profile: &str,
        real: bool,
    ) -> std::process::Output {
        use sqlx::ConnectOptions;
        let mut command = tokio::process::Command::new("/usr/bin/python3");
        self.evidence_env(&mut command);
        let path = |name: &str| {
            if real {
                PathBuf::from(std::env::var_os(name).unwrap())
            } else {
                self.slot.join("missing-fixture")
            }
        };
        command
            .env(
                "DATABASE_URL",
                pool.connect_options().to_url_lossy().as_str(),
            )
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../scripts/coordinate-offline-candidate-docker.py"),
            )
            .arg("--worker")
            .arg(std::env::var_os("AUTOFACTUM_TEST_WORKER_BINARY").unwrap())
            .arg("--candidate-root")
            .arg(self.fixture.root.path())
            .arg("--slot")
            .arg(&self.slot)
            .arg("--run")
            .arg(self.fixture.grant.run_id.into_uuid().to_string())
            .arg("--grant")
            .arg(self.grant_id.to_string())
            .arg("--profile")
            .arg(profile);
        if profile == "rust-sql-v1" {
            command
                .arg("--trusted-checkout")
                .arg(path("AUTOFACTUM_PREFLIGHT_TRUSTED"));
        } else {
            command
                .arg("--node-distribution")
                .arg(path("AUTOFACTUM_PREFLIGHT_NODE"))
                .arg("--cache-seed")
                .arg(path("AUTOFACTUM_PREFLIGHT_CACHE"));
        }
        command.output().await.unwrap()
    }

    fn evidence_env(&self, command: &mut tokio::process::Command) {
        if let Some(dir) = self.evidence.as_ref().map(|d| d.path()) {
            command
                .env("AUTOFACUM_CANDIDATE_EVIDENCE_ROOT", dir.join("evidence"))
                .env("AUTOFACUM_EVIDENCE_TESSERACT", dir.join("ocr"))
                .env("AUTOFACUM_EVIDENCE_TESSDATA", dir);
        }
    }

    async fn binary(&self, pool: &PgPool, profile: &str) -> std::process::Output {
        self.binary_mode(pool, profile, "--reconcile-isolated-docker")
            .await
    }

    pub(super) async fn binary_mode(
        &self,
        pool: &PgPool,
        profile: &str,
        mode: &str,
    ) -> std::process::Output {
        use sqlx::ConnectOptions;
        let binary = std::env::var_os("AUTOFACTUM_TEST_WORKER_BINARY").unwrap();
        let mut command = tokio::process::Command::new(binary);
        self.evidence_env(&mut command);
        command
            .env(
                "DATABASE_URL",
                pool.connect_options().to_url_lossy().as_str(),
            )
            .env("AUTOFACUM_CANDIDATE_ROOT", self.fixture.root.path())
            .env_remove("AUTOFACUM_CANDIDATE_RUNNER_URL")
            .env_remove("DOCKER_HOST")
            .arg(mode)
            .arg(self.fixture.grant.run_id.into_uuid().to_string())
            .arg(&self.slot)
            .arg(self.grant_id.to_string())
            .arg(profile)
            .output()
            .await
            .unwrap()
    }
}

#[sqlx::test(migrations = "../storage/migrations")]
#[ignore = "requires the built normal worker binary and disposable PostgreSQL"]
async fn artifact_scheduler_isolated_docker_binary_restart(pool: PgPool) {
    let trial = Trial::prepare(pool.clone(), OfflineDockerProfile::Build, true).await;
    let source_grant = trial.source_grant.as_ref().unwrap();
    let run = trial
        .fixture
        .database
        .load_run(trial.fixture.grant.run_id)
        .await
        .unwrap();
    assert!(
        !trial
            .fixture
            .harness()
            .with_candidate_provision(trial.fixture.root.path())
            .unwrap()
            .advance_run(run, &trial.fixture.bundle)
            .await
            .unwrap()
    );
    trial.assert_pending().await;
    assert!(!trial.binary(&pool, "build").await.status.success());
    assert!(!trial.slot.join("request.json").exists());
    trial.record("grant.json", &trial.grant);
    assert!(!trial.binary(&pool, "browser").await.status.success());
    assert!(!trial.binary(&pool, "lightweight").await.status.success());
    assert!(!trial.slot.join("request.json").exists());
    trial.assert_pending().await;

    let first = trial.binary(&pool, "build").await;
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(first.stdout, b"awaiting operator\n");
    trial.record("claimed.json", &trial.grant);
    let claimed = trial.binary(&pool, "build").await;
    assert!(claimed.status.success());
    assert_eq!(claimed.stdout, b"operator claim pending or interrupted\n");
    trial.assert_pending().await;

    trial.record("result.json", &fixture_passed_result(&trial.grant));
    let passed = trial.binary(&pool, "build").await;
    assert!(
        passed.status.success(),
        "{}",
        String::from_utf8_lossy(&passed.stderr)
    );
    assert_eq!(passed.stdout, b"isolated test node passed (offline only)\n");
    let receipt = trial.receipt().await.unwrap();
    assert!(trial.binary(&pool, "build").await.status.success());
    assert_eq!(trial.receipt().await.unwrap(), receipt);
    assert_eq!(trial.fixture.status().await, NodeExecutionStatus::Succeeded);
    let database = &trial.fixture.database;
    let id = trial.fixture.grant.run_id;
    assert_eq!(
        database.load_run(id).await.unwrap().status,
        RunStatus::Running
    );
    assert!(
        database
            .list_waiting_pull_request_approval_gates()
            .await
            .unwrap()
            .is_empty()
    );

    // Both independent grants and original evidence are necessary on restart.
    fs::rename(source_grant, source_grant.with_extension("revoked")).unwrap();
    assert!(!trial.binary(&pool, "build").await.status.success());
    fs::rename(source_grant.with_extension("revoked"), source_grant).unwrap();
    fs::remove_file(trial.slot.join("grant.json")).unwrap();
    assert!(!trial.binary(&pool, "build").await.status.success());
    assert_eq!(trial.receipt().await.unwrap(), receipt);
    assert_eq!(trial.fixture.requests.load(Ordering::SeqCst), 0);
}

#[sqlx::test(migrations = "../storage/migrations")]
#[ignore = "requires the built worker, disposable PostgreSQL, and pinned Docker/Node/cache fixtures"]
async fn artifact_scheduler_isolated_docker_binary_real(pool: PgPool) {
    for (profile, arg) in [
        (OfflineDockerProfile::Build, "build"),
        (OfflineDockerProfile::Browser, "browser"),
    ] {
        let trial = Trial::prepare(pool.clone(), profile, true).await;
        trial.record("grant.json", &trial.grant);
        let first = trial.binary(&pool, arg).await;
        assert!(
            first.status.success(),
            "{}",
            String::from_utf8_lossy(&first.stderr)
        );
        assert_eq!(first.stdout, b"awaiting operator\n");
        trial.assert_pending().await;

        trial.run_real_operator();
        let passed = trial.binary(&pool, arg).await;
        assert!(
            passed.status.success(),
            "{}",
            String::from_utf8_lossy(&passed.stderr)
        );
        assert_eq!(passed.stdout, b"isolated test node passed (offline only)\n");
        let receipt = trial.receipt().await.unwrap();
        assert!(trial.binary(&pool, arg).await.status.success());
        assert_eq!(trial.receipt().await.unwrap(), receipt);
        assert_eq!(trial.fixture.status().await, NodeExecutionStatus::Succeeded);
        assert_eq!(trial.fixture.requests.load(Ordering::SeqCst), 0);
    }
}

#[sqlx::test(migrations = "../storage/migrations")]
#[ignore = "requires the compiled worker, Linux libseccomp and disposable PostgreSQL"]
async fn artifact_scheduler_isolated_docker_coordinator_denials(pool: PgPool) {
    let trial = Trial::prepare(pool.clone(), OfflineDockerProfile::Build, true).await;
    let marker = trial.slot.join("coordinator-dispatch.json");
    assert!(
        !trial
            .coordinate(&pool, "build", false)
            .await
            .status
            .success()
    );
    assert!(!marker.exists());
    assert!(!trial.slot.join("request.json").exists());
    trial.record("grant.json", &trial.grant);
    assert!(
        !trial
            .coordinate(&pool, "browser", false)
            .await
            .status
            .success()
    );
    assert!(!marker.exists());
    assert!(!trial.slot.join("request.json").exists());

    // Existing claim without a result: the underlying worker exits zero, but
    // orchestration must not return success or dispatch the adapter.
    assert!(trial.binary(&pool, "build").await.status.success());
    trial.record("claimed.json", &trial.grant);
    let claim = fs::read(trial.slot.join("claimed.json")).unwrap();
    let pending = trial.coordinate(&pool, "build", false).await;
    assert!(!pending.status.success());
    assert!(String::from_utf8_lossy(&pending.stderr).contains("claim is pending"));
    assert!(!marker.exists());
    assert_eq!(fs::read(trial.slot.join("claimed.json")).unwrap(), claim);
    trial.assert_pending().await;

    // A real adapter rejection produces a matching failure, not a receipt.
    let rejected = Trial::prepare(pool.clone(), OfflineDockerProfile::Build, true).await;
    rejected.record("grant.json", &rejected.grant);
    assert!(
        !rejected
            .coordinate(&pool, "build", false)
            .await
            .status
            .success()
    );
    assert!(rejected.slot.join("coordinator-dispatch.json").is_file());
    let failed: Value =
        serde_json::from_slice(&fs::read(rejected.slot.join("result.json")).unwrap()).unwrap();
    assert_eq!(failed["status"], "failed");
    assert_eq!(rejected.fixture.status().await, NodeExecutionStatus::Failed);
    assert!(rejected.receipt().await.is_none());
    assert!(
        !rejected
            .coordinate(&pool, "build", false)
            .await
            .status
            .success()
    );
    assert_eq!(rejected.fixture.requests.load(Ordering::SeqCst), 0);
}

#[sqlx::test(migrations = "../storage/migrations")]
#[ignore = "requires the compiled worker, disposable PostgreSQL, and pinned Docker/Node/cache fixtures"]
async fn artifact_scheduler_isolated_docker_coordinator_real(pool: PgPool) {
    for (profile, arg) in [
        (OfflineDockerProfile::Build, "build"),
        (OfflineDockerProfile::Browser, "browser"),
    ] {
        let trial = Trial::prepare(pool.clone(), profile, true).await;
        trial.record("grant.json", &trial.grant);
        trial.assert_pending().await;
        assert!(!trial.slot.join("request.json").exists());
        let passed = trial.coordinate(&pool, arg, true).await;
        assert!(
            passed.status.success(),
            "{arg}: {}",
            String::from_utf8_lossy(&passed.stderr)
        );
        assert_eq!(passed.stdout, b"isolated test node passed (offline only)\n");
        let receipt = trial.receipt().await.unwrap();
        assert!(trial.slot.join("coordinator-dispatch.json").is_file());
        assert_eq!(trial.fixture.status().await, NodeExecutionStatus::Succeeded);
        assert_eq!(
            trial
                .fixture
                .database
                .load_run(trial.fixture.grant.run_id)
                .await
                .unwrap()
                .status,
            RunStatus::Running
        );
        assert!(
            trial
                .fixture
                .database
                .list_waiting_pull_request_approval_gates()
                .await
                .unwrap()
                .is_empty()
        );
        // Recovery must not invoke the adapter: these fixture paths are absent.
        assert!(trial.coordinate(&pool, arg, false).await.status.success());
        assert_eq!(trial.receipt().await.unwrap(), receipt);
        fs::remove_file(trial.slot.join("grant.json")).unwrap();
        assert!(!trial.coordinate(&pool, arg, false).await.status.success());
        assert_eq!(trial.receipt().await.unwrap(), receipt);
        assert_eq!(trial.fixture.requests.load(Ordering::SeqCst), 0);
    }
}

#[sqlx::test(migrations = "../storage/migrations")]
#[ignore = "requires the compiled worker, disposable PostgreSQL, and pinned Docker/Node/cache fixtures"]
async fn artifact_scheduler_isolated_docker_browser_evidence(pool: PgPool) {
    use sha2::{Digest, Sha256};

    let trial = Trial::prepare(pool.clone(), OfflineDockerProfile::BrowserEvidence, true).await;
    trial.assert_pending().await;
    trial.record("grant.json", &trial.grant);
    let grant_path = trial.source_grant.as_ref().unwrap();
    let grant = fs::read(grant_path).unwrap();
    for names in [
        json!([]),
        json!(["wrong.png"]),
        json!(["review.png", "extra.png"]),
    ] {
        let mut denied: Value = serde_json::from_slice(&grant).unwrap();
        denied["reviewArtifactNames"] = names;
        fs::write(grant_path, serde_json::to_vec(&denied).unwrap()).unwrap();
        assert!(
            !trial
                .coordinate(&pool, "browser-evidence", false)
                .await
                .status
                .success()
        );
        assert!(!trial.slot.join("request.json").exists());
    }
    fs::write(grant_path, grant).unwrap();
    let reserved = trial.binary(&pool, "browser-evidence").await;
    assert!(
        reserved.status.success(),
        "{}",
        String::from_utf8_lossy(&reserved.stderr)
    );
    assert_eq!(reserved.stdout, b"awaiting operator\n");

    let dir = trial.evidence.as_ref().unwrap().path();
    let ocr_path = dir.join("ocr");
    let ocr = fs::read(&ocr_path).unwrap();
    // Simulate a secret in OCR output on the real captured PNG. No pass may
    // exist before successful image decode and a clean scan.
    fs::write(
        &ocr_path,
        b"#!/bin/sh\nread -r magic && [ \"$magic\" = P6 ] && printf FIXTURE_SECRET\n",
    )
    .unwrap();
    let denied = trial.coordinate(&pool, "browser-evidence", true).await;
    assert!(!denied.status.success());
    assert!(denied.stdout.is_empty());
    assert!(
        !denied
            .stderr
            .windows(b"FIXTURE_SECRET".len())
            .any(|w| w == b"FIXTURE_SECRET")
    );
    assert!(!trial.slot.join("receipt.json").exists());
    trial.assert_pending().await;
    let png_path = trial.slot.join("review.png");
    let png = fs::read(&png_path).unwrap_or_else(|_| {
        panic!(
            "no private capture; dispatch={}, claim={}, result={}; {}",
            trial.slot.join("coordinator-dispatch.json").exists(),
            trial.slot.join("claimed.json").exists(),
            trial.slot.join("result.json").exists(),
            String::from_utf8_lossy(&denied.stderr)
        )
    });
    assert_eq!(
        fs::metadata(&png_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let sha = format!("{:x}", Sha256::digest(&png));

    // Repair the test scanner only; reuse the exact result, never redispatch.
    fs::write(&ocr_path, ocr).unwrap();
    let passed = trial.coordinate(&pool, "browser-evidence", false).await;
    assert!(
        passed.status.success(),
        "{}",
        String::from_utf8_lossy(&passed.stderr)
    );
    assert_eq!(passed.stdout, b"isolated test node passed (offline only)\n");
    let receipt = trial.receipt().await.unwrap();
    let expected = json!({
        "name": "review.png", "mediaType": "image/png", "sizeBytes": png.len(), "sha256": sha,
    });
    assert_eq!(receipt["handoff"]["screenshot"], expected);
    let run = trial
        .fixture
        .database
        .load_run(trial.fixture.grant.run_id)
        .await
        .unwrap();
    assert_eq!(run.status, RunStatus::Running);
    let PinnedTest { tested, .. } = inspect_artifact_test(
        &trial.fixture.database,
        trial.fixture.grant.run_id,
        &trial.fixture.grant,
    )
    .await
    .unwrap();
    assert_eq!(tested.output, Some(json!({"status": "passed"})));
    git(
        trial.candidate.git_dir(),
        &["fsck", "--full", "--no-reflogs", "--no-dangling"],
    );
    assert!(
        serde_json::to_value(trial.candidate.receipt())
            .unwrap()
            .get("evidence_sha256")
            .is_none()
    );
    assert!(
        fs::read_dir(dir.join("evidence/published"))
            .unwrap()
            .next()
            .is_none()
    );

    let withheld = trial.slot.join("withheld.png");
    fs::rename(&png_path, &withheld).unwrap();
    assert!(
        !trial
            .coordinate(&pool, "browser-evidence", false)
            .await
            .status
            .success()
    );
    std::os::unix::fs::symlink(&withheld, &png_path).unwrap();
    assert!(
        !trial
            .coordinate(&pool, "browser-evidence", false)
            .await
            .status
            .success()
    );
    fs::remove_file(&png_path).unwrap();
    fs::rename(&withheld, &png_path).unwrap();
    let mut changed = png.clone();
    *changed.last_mut().unwrap() ^= 1;
    fs::write(&png_path, changed).unwrap();
    assert!(
        !trial
            .coordinate(&pool, "browser-evidence", false)
            .await
            .status
            .success()
    );
    fs::write(&png_path, png).unwrap();
    fs::set_permissions(&png_path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(
        !trial
            .coordinate(&pool, "browser-evidence", false)
            .await
            .status
            .success()
    );
    fs::set_permissions(&png_path, fs::Permissions::from_mode(0o600)).unwrap();
    assert!(
        trial
            .coordinate(&pool, "browser-evidence", false)
            .await
            .status
            .success()
    );
    fs::remove_file(grant_path).unwrap();
    assert!(
        !trial
            .coordinate(&pool, "browser-evidence", false)
            .await
            .status
            .success()
    );
    assert_eq!(trial.receipt().await.unwrap(), receipt);
    assert_eq!(trial.fixture.requests.load(Ordering::SeqCst), 0);
}

impl Trial {
    pub(super) async fn capture(pool: PgPool) -> Self {
        let trial = Self::prepare(pool.clone(), OfflineDockerProfile::BrowserEvidence, true).await;
        trial.record("grant.json", &trial.grant);
        let output = trial.coordinate(&pool, "browser-evidence", true).await;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(output.stdout, b"isolated test node passed (offline only)\n");
        trial
    }

    // Recover through the real reconciler, not a caller's result or claimed
    // output. Use the same digest for the exact bytes copied by the fixture.
    pub(super) async fn verified_capture(&self) -> Result<Vec<u8>, HarnessError> {
        let dir = self.evidence.as_ref().unwrap().path();
        let outcome = offline::reconcile_isolated_docker_run(
            self.fixture.database.clone(),
            self.fixture.root.path(),
            self.fixture.grant.run_id,
            &self.slot,
            self.grant_id,
            self.profile,
            Some(offline::OfflineDockerEvidenceConfig {
                root: dir.join("evidence"),
                tesseract: dir.join("ocr"),
                tessdata: dir.into(),
            }),
        )
        .await?;
        if outcome.state != OfflineDockerState::Passed {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        let receipt = self
            .receipt()
            .await
            .ok_or(HarnessError::ArtifactIntakeDenied)?;
        let descriptor = &receipt["handoff"]["screenshot"];
        let bytes = OfflineDockerScheduler::open(&self.slot)
            .and_then(|slot| slot.read_screenshot())
            .map_err(|_| HarnessError::ArtifactIntakeDenied)?;
        if descriptor
            != &json!({
                "name": SCREENSHOT_NAME, "mediaType": "image/png",
                "sizeBytes": bytes.len(), "sha256": format!("{:x}", Sha256::digest(&bytes))
            })
        {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        Ok(bytes)
    }
}

#[sqlx::test(migrations = "../storage/migrations")]
#[ignore = "requires pinned local Docker validators, worker binary and disposable PostgreSQL"]
async fn artifact_scheduler_rust_sql_v1_real_and_restart(pool: PgPool) {
    let trial = Trial::prepare(pool.clone(), OfflineDockerProfile::RustSql, true).await;
    let profile = "rust-sql-v1";
    let proposed = trial
        .binary_mode(&pool, profile, "--describe-mixed-validation")
        .await;
    assert!(
        proposed.status.success(),
        "{}",
        String::from_utf8_lossy(&proposed.stderr)
    );
    let grant: OfflineDockerGrant = serde_json::from_slice(&proposed.stdout).unwrap();
    assert_eq!(grant, trial.grant);
    trial.record("grant.json", &grant);
    assert!(!trial.binary(&pool, "build").await.status.success());
    let passed = trial.coordinate(&pool, profile, true).await;
    assert!(
        passed.status.success(),
        "{}",
        String::from_utf8_lossy(&passed.stderr)
    );
    let proof = trial.receipt().await.unwrap();
    let result_raw = fs::read(trial.slot.join("result.json")).unwrap();
    let result: Value = serde_json::from_slice(&result_raw).unwrap();
    assert_eq!(result["evidence"]["rust"]["version"], "rust-validation-v1");
    assert_eq!(
        result["evidence"]["sql"]["fixtureChecks"],
        json!([
            "fresh",
            "populated-upgrade",
            "same-database-repeat",
            "rollback"
        ])
    );
    eprintln!("verified mixed evidence: {}", result["evidence"]);
    assert!(
        trial
            .coordinate(&pool, profile, true)
            .await
            .status
            .success()
    );
    assert_eq!(trial.receipt().await.unwrap(), proof);
    assert_eq!(trial.fixture.status().await, NodeExecutionStatus::Succeeded);

    // Result replay into a different authorized Run cannot pass or change SQL state.
    let other = Trial::prepare(pool.clone(), OfflineDockerProfile::RustSql, true).await;
    other.record("grant.json", &other.grant);
    assert!(other.binary(&pool, profile).await.status.success());
    other.record("claimed.json", &other.grant);
    assert!(
        !other
            .coordinate(&pool, profile, false)
            .await
            .status
            .success()
    );
    assert!(!other.slot.join("coordinator-dispatch.json").exists());
    other.assert_pending().await;
    other.record("result.json", &result);
    assert!(!other.binary(&pool, profile).await.status.success());
    other.assert_pending().await;

    let result_path = trial.slot.join("result.json");
    fs::remove_file(&result_path).unwrap();
    let mut drift = result;
    drift["evidence"]["sql"]["commandSha256"] = json!("0".repeat(64));
    trial.record("result.json", &drift);
    assert!(!trial.binary(&pool, profile).await.status.success());
    fs::remove_file(&result_path).unwrap();
    trial.record(
        "result.json",
        &serde_json::from_slice::<Value>(&result_raw).unwrap(),
    );
    fs::remove_file(trial.source_grant.as_ref().unwrap()).unwrap();
    assert!(!trial.binary(&pool, profile).await.status.success());
    assert_eq!(trial.receipt().await.unwrap(), proof);
    assert_eq!(trial.fixture.requests.load(Ordering::SeqCst), 0);
}
