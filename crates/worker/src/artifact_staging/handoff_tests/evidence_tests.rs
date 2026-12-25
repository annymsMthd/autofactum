use super::*;
use crate::review_evidence::{ReviewEvidenceGuard, ScanFailure, SecretRules, VisibleTextReader};
use autofactum_workflow_schema::{
    ArtifactError, ArtifactGuard, ArtifactPolicy, IMPLEMENTATION_ARTIFACT_VERSION,
    ImplementationArtifact, InspectedArtifactBase, ReviewArtifact, TextChange,
    prepare_implementation_artifact,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{
    collections::BTreeMap,
    time::{Duration, SystemTime},
};

struct Policy;
impl ArtifactGuard for Policy {
    fn allows_repository(&self, repository: &str) -> bool {
        repository == "fixture/repo"
    }

    fn allows_text_path(&self, _: &str, path: &str) -> bool {
        path == "new.txt"
    }

    fn allows_review_artifact(&self, repository: &str, name: &str) -> bool {
        self.allows_repository(repository) && name == "screens/review.png"
    }

    fn scan_bytes(&self, _: &[u8]) -> Result<(), ArtifactError> {
        Ok(())
    }

    // Demonstrate that a less strict preflight cannot bypass the worker guard.
    fn validate_and_scan_image(
        &self,
        _: &autofactum_workflow_schema::ValidatedReviewArtifact,
    ) -> Result<(), ArtifactError> {
        Ok(())
    }
}

struct Ocr(Result<Vec<u8>, ScanFailure>);
impl VisibleTextReader for Ocr {
    fn read_text(&self, _: File) -> Result<Vec<u8>, ScanFailure> {
        self.0.clone()
    }
}

struct Access(RunId, &'static str, Cell<usize>);
impl EvidenceAccess for Access {
    fn can_read_run(&self, run_id: RunId, repository: &str) -> bool {
        self.2.set(self.2.get() + 1);
        self.0 == run_id && self.1 == repository
    }
}

fn png() -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
    encoder.set_color(png::ColorType::Rgb);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[2, 4, 8]).unwrap();
    writer.finish().unwrap();
    bytes
}

fn prepare(
    root: &Path,
    bytes: &[u8],
    guard: &impl ArtifactGuard,
) -> PreparedImplementationArtifact {
    let base = parse_oid(source_git(&root.join("source"), &["rev-parse", "HEAD"])).unwrap();
    prepare_implementation_artifact(
        &ImplementationArtifact {
            api_version: IMPLEMENTATION_ARTIFACT_VERSION.into(),
            repository: "fixture/repo".into(),
            base_sha: base.clone(),
            changes: vec![TextChange::Add {
                path: "new.txt".into(),
                content: "clean".into(),
            }],
            review_artifacts: vec![ReviewArtifact {
                name: "screens/review.png".into(),
                media_type: "image/png".into(),
                size_bytes: bytes.len(),
                sha256: hex(&Sha256::digest(bytes)),
                content_base64: STANDARD.encode(bytes),
            }],
        },
        &InspectedArtifactBase {
            repository: "fixture/repo",
            inspected_sha: &base,
            live_sha: &base,
            entries: &BTreeMap::new(),
        },
        &ArtifactPolicy::default(),
        guard,
    )
    .unwrap()
}

fn stage(root: &Path, run: RunId, prepared: &PreparedImplementationArtifact) -> VerifiedCandidate {
    ArtifactStagingStore::open(&root.join("store"))
        .unwrap()
        .stage(
            run,
            "implementation",
            &trusted(&root.join("source")),
            prepared,
        )
        .unwrap()
}

fn test(candidate: &VerifiedCandidate, root: &Path, runtime: u8) -> CandidateTestReceipt {
    candidate
        .test_in(root, "tests", |snapshot| {
            assert_eq!(fs::read(snapshot.join("new.txt")).unwrap(), b"clean");
            assert!(!snapshot.join("screens").exists());
            Ok([runtime; 32])
        })
        .unwrap()
}

fn setup_fixture(root: &Path) -> (PathBuf, FakeProvider) {
    fixture(root);
    let source = root.join("source");
    source_git(&source, &["rm", "link"]);
    source_git(&source, &["commit", "-qm", "regular-files-only"]);
    let evidence = root.join("evidence");
    private_dir(&evidence).unwrap();
    (
        evidence,
        FakeProvider {
            submissions: Cell::new(0),
            state: Cell::new("absent"),
            publish_on_attempt: true,
        },
    )
}

#[test]
fn evidence_store_rejects_checkout_and_non_private_roots() {
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let (evidence, _) = setup_fixture(temp.path());
    let tracked = temp.path().join("source/private");
    private_dir(&tracked).unwrap();
    assert!(matches!(
        ReviewEvidenceStore::open(&tracked),
        Err(EvidenceError::Store)
    ));
    fs::set_permissions(&evidence, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        ReviewEvidenceStore::open(&evidence),
        Err(EvidenceError::Store)
    ));
}

#[tokio::test]
async fn evidence_recovers_exact_pr_privately_without_git_objects() {
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let root = temp.path();
    let (evidence, provider) = setup_fixture(root);
    let store = ReviewEvidenceStore::open(&evidence).unwrap();
    let image = png();
    let rules = SecretRules::compile(&["FIXTURE_SECRET"]).unwrap();
    let ocr = Ocr(Ok(vec![]));
    let guard = ReviewEvidenceGuard::new(&Policy, &rules, &ocr);
    let prepared = prepare(root, &image, &guard);
    let candidate = stage(root, run_id(), &prepared);
    let receipt = test(&candidate, root, 3);
    let action = candidate.plan_pull_request(&receipt, metadata()).unwrap();
    assert_eq!(action.plan().files.len(), 1);
    assert_eq!(action.plan().files[0].path, "new.txt");
    assert_eq!(action.plan().body, "Fixture PR");
    let serialized = serde_json::to_string(&action).unwrap();
    assert!(!serialized.contains("screens/review.png"));
    assert!(!serialized.contains(&STANDARD.encode(&image)));

    let approval = action.approval_digest();
    assert_eq!(
        candidate
            .submit_pull_request(&action, &approval, &provider)
            .await,
        Err(HandoffError::EvidenceRequired)
    );
    assert_eq!(
        store
            .submit_pull_request(&candidate, &action, &[0; 32], &provider, &prepared, &guard)
            .await,
        Err(EvidenceError::Handoff(HandoffError::ApprovalMismatch))
    );
    assert_eq!(provider.submissions.get(), 0);
    assert_eq!(
        store
            .submit_pull_request(&candidate, &action, &approval, &provider, &prepared, &guard)
            .await,
        Err(EvidenceError::Handoff(HandoffError::Unresolved))
    );

    let pr = ReviewPr {
        number: 42,
        head_sha: "a".repeat(40),
    };
    let access = Access(run_id(), "fixture/repo", Cell::new(0));
    assert!(matches!(
        store.retrieve(&access, run_id(), &action, &pr),
        Err(EvidenceError::NotFound)
    ));
    drop(store);
    drop(candidate);

    let store = ReviewEvidenceStore::open(&evidence).unwrap();
    let candidate = stage(root, run_id(), &prepared);
    let receipt = serde_json::from_slice(&serde_json::to_vec(&receipt).unwrap()).unwrap();
    let action = candidate.plan_pull_request(&receipt, metadata()).unwrap();
    for _ in 0..2 {
        assert_eq!(
            store
                .submit_pull_request(&candidate, &action, &approval, &provider, &prepared, &guard)
                .await
                .unwrap()
                .pull_request_number,
            pr.number
        );
    }
    assert_eq!(provider.submissions.get(), 1);
    let images = store.retrieve(&access, run_id(), &action, &pr).unwrap();
    assert_eq!(images.len(), 1);
    let item = &images[0];
    assert_eq!(item.name, "screens/review.png");
    assert_eq!(item.media_type, "image/png");
    assert_eq!(item.bytes, image);

    let foreign_run = RunId::from_uuid(uuid::Uuid::now_v7());
    let foreign = Access(foreign_run, "fixture/repo", Cell::new(0));
    assert!(matches!(
        store.retrieve(&foreign, run_id(), &action, &pr),
        Err(EvidenceError::Denied)
    ));
    assert_eq!(foreign.2.get(), 1);
    assert!(matches!(
        store.retrieve(&foreign, foreign_run, &action, &pr),
        Err(EvidenceError::Denied)
    ));
    assert_eq!(foreign.2.get(), 1);
    let foreign_repo = Access(run_id(), "foreign/repo", Cell::new(0));
    assert!(matches!(
        store.retrieve(&foreign_repo, run_id(), &action, &pr),
        Err(EvidenceError::Denied)
    ));

    let changed = candidate
        .plan_pull_request(&test(&candidate, root, 5), metadata())
        .unwrap();
    assert!(matches!(
        store.retrieve(&access, run_id(), &changed, &pr),
        Err(EvidenceError::NotFound)
    ));
    let stale = ReviewPr {
        head_sha: "b".repeat(40),
        ..pr.clone()
    };
    assert!(matches!(
        store.retrieve(&access, run_id(), &action, &stale),
        Err(EvidenceError::NotFound)
    ));
    let other = ReviewPr {
        number: 43,
        ..pr.clone()
    };
    assert!(matches!(
        store.retrieve(&access, run_id(), &action, &other),
        Err(EvidenceError::NotFound)
    ));

    // The original bytes aren't even a dangling Git object in either repository.
    let mut cmd = repo(candidate.git_dir());
    cmd.args(["hash-object", "--stdin"]);
    let git_oid = parse_oid(run(cmd, Some(&image)).unwrap()).unwrap();
    for git_dir in [candidate.git_dir().to_owned(), root.join("source/.git")] {
        let mut cmd = repo(&git_dir);
        cmd.args(["cat-file", "-e", &git_oid]);
        assert_eq!(run(cmd, None), Err(StagingError::Git));
    }

    let slot = evidence.join(hex(&approval));
    let blob = slot.join(hex(&item.sha256));
    assert_eq!(
        fs::metadata(&slot).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&blob).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let expired = evidence.join("attempt-expired");
    let fresh = evidence.join("attempt-fresh");
    for path in [&slot, &expired, &fresh] {
        private_dir(path).unwrap();
    }
    for path in [&slot, &expired] {
        File::open(path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(7200))
            .unwrap();
    }
    assert_eq!(store.reap_abandoned(Duration::from_secs(3600)).unwrap(), 1);
    assert!(!expired.exists());
    assert!(fresh.exists());
    assert_eq!(
        store.retrieve(&access, run_id(), &action, &pr).unwrap()[0].bytes,
        image
    );

    fs::write(&blob, vec![0; image.len()]).unwrap();
    assert!(matches!(
        store.retrieve(&access, run_id(), &action, &pr),
        Err(EvidenceError::Mismatch)
    ));
    assert_eq!(
        store
            .submit_pull_request(&candidate, &action, &approval, &provider, &prepared, &guard)
            .await,
        Err(EvidenceError::Mismatch)
    );
    assert_eq!(provider.submissions.get(), 1);
}

#[tokio::test]
async fn invalid_or_mismatched_evidence_never_reaches_submission() {
    let temp = tempfile::tempdir_in("/tmp").unwrap();
    let root = temp.path();
    let (evidence, provider) = setup_fixture(root);
    let store = ReviewEvidenceStore::open(&evidence).unwrap();
    let rules = SecretRules::compile(&["FIXTURE_SECRET"]).unwrap();
    let ocr = Ocr(Ok(vec![]));
    let guard = ReviewEvidenceGuard::new(&Policy, &rules, &ocr);
    let image = png();
    let prepared = prepare(root, &image, &guard);
    let invalid = prepare(root, &image[..12], &Policy);
    let candidate = stage(root, run_id(), &prepared);
    let action = candidate
        .plan_pull_request(&test(&candidate, root, 3), metadata())
        .unwrap();
    assert_eq!(
        store
            .submit_pull_request(
                &candidate,
                &action,
                &action.approval_digest(),
                &provider,
                &invalid,
                &guard
            )
            .await,
        Err(EvidenceError::Mismatch)
    );

    let malformed_candidate = stage(root, run_id(), &invalid);
    assert_eq!(
        candidate.receipt().tree_sha(),
        malformed_candidate.receipt().tree_sha()
    );
    let bad = malformed_candidate
        .plan_pull_request(&test(&malformed_candidate, root, 3), metadata())
        .unwrap();
    assert_eq!(
        store
            .submit_pull_request(
                &malformed_candidate,
                &bad,
                &bad.approval_digest(),
                &provider,
                &invalid,
                &guard
            )
            .await,
        Err(EvidenceError::Validation(ArtifactError::BinaryRejected))
    );
    for (outcome, expected) in [
        (
            Ok(b"visible FIXTURE_SECRET".to_vec()),
            ArtifactError::SecretDetected,
        ),
        (
            Err(ScanFailure::Unavailable),
            ArtifactError::ScannerUnavailable,
        ),
    ] {
        let ocr = Ocr(outcome);
        let guard = ReviewEvidenceGuard::new(&Policy, &rules, &ocr);
        assert_eq!(
            store
                .submit_pull_request(
                    &candidate,
                    &action,
                    &action.approval_digest(),
                    &provider,
                    &prepared,
                    &guard
                )
                .await,
            Err(EvidenceError::Validation(expected))
        );
    }
    fs::write(candidate.git_dir().with_file_name("receipt.json"), "{}").unwrap();
    assert_eq!(
        store
            .submit_pull_request(
                &candidate,
                &action,
                &action.approval_digest(),
                &provider,
                &prepared,
                &guard
            )
            .await,
        Err(EvidenceError::Handoff(HandoffError::Staging(
            StagingError::InvalidCandidate
        )))
    );
    assert_eq!(provider.submissions.get(), 0);
    assert_eq!(fs::read_dir(evidence).unwrap().count(), 0);
}
