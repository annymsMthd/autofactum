use super::*;
use crate::offline_docker::*;
use offline::IsolatedDockerTest;
use std::{io::Write, os::unix::fs::OpenOptionsExt};

struct Trial {
    fixture: Fixture,
    slot: PathBuf,
    grant_id: uuid::Uuid,
    profile: OfflineDockerProfile,
    candidate: VerifiedCandidate,
    grant: OfflineDockerGrant,
}

impl Trial {
    async fn new(pool: PgPool, profile: OfflineDockerProfile) -> Self {
        let mut fixture = Fixture::new(pool).await;
        fixture.bundle.workflow.spec.nodes.retain(|n| n.id != "pr");
        fixture.grant.blueprint_sha256 =
            digest_json(&serde_json::to_value(&fixture.bundle).unwrap()).unwrap();
        let source = &fixture.grant.local_repository;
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
        fixture.grant.inspected_base = git(source, &["rev-parse", "HEAD"]);
        fixture
            .init(json!({
                "apiVersion": "autofactum.dev/implementation-artifact/v1alpha1",
                "repository": REPOSITORY,
                "baseSha": fixture.grant.inspected_base,
                "changes": [{"kind":"add", "path":"frontend/src/docker-preflight-fixture.ts",
                             "content":"export const dockerPreflightFixture = true;\n"}]
            }))
            .await;

        let harness = fixture.harness();
        let run_id = fixture.grant.run_id;
        let PinnedTest {
            producer_id,
            implementation_output_sha256,
            manifest,
            ..
        } = harness
            .inspect_artifact_test(run_id, &fixture.grant)
            .await
            .unwrap();
        let prepared = prepare_candidate(
            run_id,
            &fixture.grant,
            &producer_id,
            implementation_output_sha256,
            manifest,
        )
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
        let slot = fixture.root.path().join("docker-slot");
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
        Self {
            fixture,
            slot,
            grant_id,
            profile,
            candidate,
            grant,
        }
    }

    fn record(&self, name: &str, body: &impl Serialize) {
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
        Harness::new(
            self.fixture.database.clone(),
            self.fixture.root.path(),
            "http://factory.invalid".into(),
            "http://127.0.0.1:1".into(),
        )
        .unwrap()
        .reconcile_isolated_docker_test(&self.fixture.grant, self.fixture.staging(), config)
        .await
    }

    async fn reconcile(&self) -> Result<OfflineDockerState, HarnessError> {
        self.reconcile_with(IsolatedDockerTest {
            slot: &self.slot,
            grant_id: self.grant_id,
            profile: self.profile,
        })
        .await
    }

    async fn receipt(&self) -> Option<Value> {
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

        // Act as the external operator; the scheduler has no Docker client.
        let out = Command::new("/usr/bin/python3")
            .arg(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../../scripts/run-offline-candidate-docker.py"),
            )
            .arg("--slot")
            .arg(&trial.slot)
            .arg("--receipt")
            .arg(
                trial
                    .candidate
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
            "{profile:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.stdout.is_empty());
        assert_eq!(trial.reconcile().await.unwrap(), OfflineDockerState::Passed);
        let receipt = trial.receipt().await.unwrap();
        assert_eq!(trial.fixture.status().await, NodeExecutionStatus::Succeeded);
        assert_eq!(trial.reconcile().await.unwrap(), OfflineDockerState::Passed);
        assert_eq!(trial.receipt().await.unwrap(), receipt);
        assert_eq!(trial.fixture.requests.load(Ordering::SeqCst), 0);
    }
}
