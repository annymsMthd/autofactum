//! Opt-in scheduler intake and digest-gated exact publication.
pub(crate) mod offline;
mod publication;
pub(super) use publication::candidate_pr_node;

mod litellm;
mod provision;
mod validation_scope;
pub(crate) use provision::CandidateProvision;

use super::*;
use artifact_staging::{
    ArtifactStagingStore, CandidateTestReceipt, HandoffError, TrustedArtifactSource,
    VerifiedCandidate, check_source, inspect_source,
};
use autofactum_script_runner::CandidateProfileIdentity;
use autofactum_workflow_schema::{
    ArtifactError, ArtifactGuard, ArtifactPolicy, ImplementationArtifact, InspectedArtifactBase,
    LegacyTextChange, PreparedImplementationArtifact, WorkspaceAccess,
    prepare_implementation_artifact,
};
use std::path::PathBuf;

pub(super) const MAX_MANIFEST_BYTES: usize = 24 * 1024 * 1024;

/// Values must come from current worker/operator policy and a trusted inspection,
/// never issue data, resolved inputs, workflow output, or a receipt from a caller.
#[derive(Clone)]
pub(super) struct ArtifactTestGrant {
    pub run_id: RunId,
    pub profile: CandidateProfileIdentity,
    pub blueprint_sha256: [u8; 32],
    pub repository: String,
    pub inspected_base: String,
    pub local_repository: PathBuf,
    validation: validation_scope::Capability,
    pub litellm_paths: Vec<String>,
    pub guard: Arc<dyn ArtifactGuard + Send + Sync>,
    evidence: Option<Arc<provision::EvidenceGrant>>,
    docker_review: Option<provision::DockerReviewGrant>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DurableTest {
    version: u32,
    intake_sha256: [u8; 32],
    output_sha256: [u8; 32],
    test: CandidateTestReceipt,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyOutput {
    #[serde(rename = "summary")]
    _summary: Option<String>,
    files: Vec<LegacyTextChange>,
}

enum Manifest {
    Structured(ImplementationArtifact),
    Legacy(Vec<LegacyTextChange>),
}

fn decode_manifest(value: &Value) -> Result<Manifest, ArtifactError> {
    let body = serde_json::to_vec(value).map_err(|_| ArtifactError::MalformedManifest)?;
    if body.len() > MAX_MANIFEST_BYTES {
        return Err(ArtifactError::SizeExceeded);
    }
    if value.get("apiVersion").is_some() {
        let artifact = ImplementationArtifact::from_json(&body, MAX_MANIFEST_BYTES)?;
        // Ordinary node outputs appear in lineage. Never use that channel for images.
        if !artifact.review_artifacts.is_empty() {
            return Err(ArtifactError::BinaryRejected);
        }
        Ok(Manifest::Structured(artifact))
    } else {
        let legacy: LegacyOutput =
            serde_json::from_slice(&body).map_err(|_| ArtifactError::MalformedManifest)?;
        Ok(Manifest::Legacy(legacy.files))
    }
}

pub(super) fn check_manifest(value: &Value) -> Result<(), HarnessError> {
    decode_manifest(value).map(drop).map_err(Into::into)
}

pub(super) fn route(
    bundle: &WorkflowBundle,
) -> Result<Option<(&WorkflowNode, &WorkflowNode)>, HarnessError> {
    let lite = bundle
        .workflow
        .metadata
        .annotations
        .get(LITELLM_PRODUCER_ANNOTATION);
    if lite.is_some_and(|value| match value.as_str() {
        "v1" => !docker_review_workflow(bundle),
        "create-pair-v1" => docker_review_workflow(bundle) || !isolated_docker_workflow(bundle),
        _ => true,
    }) {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let nodes = &bundle.workflow.spec.nodes;
    let annotated = bundle
        .workflow
        .metadata
        .annotations
        .get(CANDIDATE_TEST_ANNOTATION);
    if annotated.is_none() && docker_review_workflow(bundle) {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let inferred = || {
        if !historical_issue_to_pr(bundle) {
            return None;
        }
        let mut candidates = nodes.iter().filter(|test| {
            matches!(test.machine.as_str(), "script.shell" | "script.python")
                && test.needs.len() == 1
                && nodes.iter().any(|producer| {
                    producer.id == test.needs[0]
                        && producer.machine == "openclaw.a2a"
                        && producer.approval.is_none()
                })
                && nodes.iter().any(|pr| {
                    pr.machine == "github.pull-request"
                        && pr.needs.iter().any(|need| need == &test.id)
                })
        });
        let candidate = candidates.next()?;
        candidates.next().is_none().then_some(candidate)
    };
    let test = if let Some(id) = annotated {
        nodes
            .iter()
            .find(|node| &node.id == id)
            .ok_or(HarnessError::InvalidNode)?
    } else if let Some(test) = inferred() {
        test
    } else {
        return Ok(None);
    };
    let [implementation] = test.needs.as_slice() else {
        return Err(HarnessError::InvalidNode);
    };
    let implementation = nodes
        .iter()
        .find(|node| &node.id == implementation)
        .filter(|node| node.machine == "openclaw.a2a" && node.approval.is_none())
        .ok_or(HarnessError::InvalidNode)?;
    if !matches!(test.machine.as_str(), "script.shell" | "script.python")
        || test.approval.is_some()
        || !test.script.as_ref().is_some_and(|script| {
            matches!(script.workspace_access, WorkspaceAccess::ReadOnly)
                && script.working_directory.is_none()
        })
    {
        return Err(HarnessError::InvalidNode);
    }
    if docker_review_workflow(bundle)
        && (isolated_docker_workflow(bundle)
            || bundle.workflow.metadata.annotations[DOCKER_REVIEW_ANNOTATION] != "v1"
            || nodes.len() != 3
            || !implementation.needs.is_empty()
            || candidate_pr_node(bundle, test).is_none())
    {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    Ok(Some((implementation, test)))
}

impl<A, S, T> Harness<A, S, T> {
    /// Execute a ready opt-in test or recover its durable successful receipt.
    /// Re-read trusted Run state, preflight with current authorization, and
    /// verify the existing candidate on every recovery. An interrupted claim
    /// (or success without a receipt) requires operator investigation.
    pub(super) async fn run_or_recover_artifact_test(
        &self,
        run_id: RunId,
        grant: &ArtifactTestGrant,
        staging: Arc<ArtifactStagingStore>,
        scratch: &Path,
    ) -> Result<
        (
            VerifiedCandidate,
            CandidateTestReceipt,
            Arc<PreparedImplementationArtifact>,
            Option<provision::LinkedEvidence>,
        ),
        HarnessError,
    > {
        let PinnedTest {
            bundle,
            tested,
            manifest,
            producer_id,
            implementation_output_sha256,
            schema,
            resolved,
            request_sha256,
            run,
        } = inspect_artifact_test(&self.repository, run_id, grant).await?;
        let (_, test) = route(&bundle)?.ok_or(HarnessError::ArtifactIntakeDenied)?;
        let runner_identity = self.runner.candidate_identity(&grant.profile).await?;
        let runtime_sha256 = parse_digest(&runner_identity.runtime_sha256)?;
        let recovering = tested.status == NodeExecutionStatus::Succeeded;
        let recorded = self
            .repository
            .load_candidate_test_receipt(run_id, &test.id)
            .await?;
        if recovering != recorded.is_some() {
            return Err(HarnessError::ArtifactIntakeDenied);
        }

        let (images, linked) = if let Some(evidence) = &grant.evidence {
            evidence
                .load(
                    &self.repository,
                    run_id,
                    &producer_id,
                    implementation_output_sha256,
                )
                .await?
        } else {
            (vec![], None)
        };
        let prepared = prepare_candidate(grant, &bundle, manifest, images).await?;
        let mut intake = json!({
            "version": 2,
            "runner": runner_identity,
            "run": run_id,
            "run_input": run.input_sha256,
            "blueprint": grant.blueprint_sha256,
            "implementation_node": producer_id,
            "implementation_output": implementation_output_sha256,
            "test_node": test.id,
            "request": request_sha256,
            "repository": prepared.repository(),
            "base": prepared.base_sha(),
            "batch": prepared.manifest_sha256(),
        });
        if let Some(linked) = &linked {
            intake["docker_review_handoff"] = json!(linked.digest()?);
        }
        let intake_sha256 = digest_json(&intake)?;
        if recovering {
            self.repository
                .verify_candidate_test_intake(run_id, &test.id, &intake_sha256)
                .await?;
        } else {
            self.repository
                .reserve_candidate_test_intake(run_id, &test.id, &intake_sha256)
                .await?;
        }

        let candidate = stage_candidate(
            staging,
            run_id,
            grant,
            &producer_id,
            prepared.clone(),
            recovering,
        )
        .await?;

        if let Some(linked) = &linked {
            linked.verify_tree(&candidate, &grant.inspected_base)?;
        }

        if let Some(recorded) = recorded {
            let receipt: DurableTest =
                serde_json::from_value(recorded).map_err(|_| HarnessError::ArtifactIntakeDenied)?;
            let output = tested
                .output
                .as_ref()
                .ok_or(HarnessError::ArtifactIntakeDenied)?;
            bundle.validate_output(test, output)?;
            if receipt.version != 2
                || receipt.intake_sha256 != intake_sha256
                || receipt.output_sha256 != digest_json(output)?
                || !receipt.test.matches_test(
                    candidate.receipt(),
                    &test.id,
                    &grant.profile,
                    &request_sha256,
                    &runtime_sha256,
                )
                || tested.output_schema_sha256 != Some(schema)
                || tested.runtime_sha256.as_ref() != Some(receipt.test.runtime_sha256())
            {
                return Err(HarnessError::ArtifactIntakeDenied);
            }
            return Ok((candidate, receipt.test, prepared, linked));
        }

        self.repository
            .claim_candidate_test(run_id, &test.id)
            .await?;
        let result = self
            .test_verified_candidate_bound(
                candidate.clone(),
                scratch,
                LocalCandidateTest {
                    run_id,
                    bundle: &bundle,
                    test_node: &test.id,
                    input: &run.input,
                    resolved: &resolved,
                },
                runner_identity,
            )
            .await;
        let (output, test_receipt) = match result {
            Ok(success) => success,
            Err(error) => {
                self.repository
                    .fail_node(run_id, &test.id, &error.safe_message())
                    .await?;
                return Err(error);
            }
        };
        let path = grant.local_repository.clone();
        let base = grant.inspected_base.clone();
        tokio::task::spawn_blocking(move || check_source(&path, &base))
            .await
            .map_err(|_| HarnessError::ArtifactIntakeDenied)?
            .map_err(HandoffError::from)?;
        let receipt = DurableTest {
            version: 2,
            intake_sha256,
            output_sha256: digest_json(&output)?,
            test: test_receipt,
        };
        if let (Some(evidence), Some(linked)) = (&grant.evidence, &linked) {
            evidence.verify_link(&self.repository, linked).await?;
        }
        self.repository
            .complete_candidate_test(
                run_id,
                &test.id,
                &output,
                &schema,
                receipt.test.runtime_sha256(),
                &serde_json::to_value(&receipt)?,
            )
            .await?;
        Ok((candidate, receipt.test, prepared, linked))
    }
}

struct PinnedTest {
    bundle: WorkflowBundle,
    tested: autofactum_storage::NodeExecutionRecord,
    manifest: Manifest,
    producer_id: String,
    implementation_output_sha256: [u8; 32],
    schema: [u8; 32],
    resolved: Value,
    request_sha256: [u8; 32],
    run: autofactum_storage::RunRecord,
}

async fn inspect_artifact_test(
    repository: &PgRunRepository,
    run_id: RunId,
    grant: &ArtifactTestGrant,
) -> Result<PinnedTest, HarnessError> {
    inspect_artifact_test_in_state(repository, run_id, grant, RunStatus::Running).await
}

async fn inspect_artifact_test_in_state(
    repository: &PgRunRepository,
    run_id: RunId,
    grant: &ArtifactTestGrant,
    required_status: RunStatus,
) -> Result<PinnedTest, HarnessError> {
    let run = repository.load_run(run_id).await?;
    let pinned = repository
        .load_blueprint_version(run.blueprint_version_id)
        .await?;
    if run_id != grant.run_id
        || run.status != required_status
        || run.input["repository"].as_str() != Some(grant.repository.as_str())
        || digest_json(&run.input)? != run.input_sha256
        || pinned.content_sha256 != grant.blueprint_sha256
        || digest_json(&pinned.definition)? != pinned.content_sha256
        || !grant.guard.allows_repository(&grant.repository)
    {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let bundle: WorkflowBundle = serde_json::from_value(pinned.definition)?;
    bundle.validate()?;
    let Some((implementation, test)) = route(&bundle)? else {
        return Err(HarnessError::ArtifactIntakeDenied);
    };
    let executions = repository.load_node_executions(run_id).await?;
    let execution = |id: &str| {
        executions
            .iter()
            .find(|record| record.node_id == id)
            .ok_or(HarnessError::ArtifactIntakeDenied)
    };
    let producer = execution(&implementation.id)?;
    let tested = execution(&test.id)?;
    if !matches!(
        tested.status,
        NodeExecutionStatus::Pending | NodeExecutionStatus::Succeeded
    ) || (required_status == RunStatus::AwaitingApproval
        && tested.status != NodeExecutionStatus::Succeeded)
        || producer.status != NodeExecutionStatus::Succeeded
        || producer.output_schema_sha256 != Some(bundle.output_schema_digest(implementation)?)
    {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    if grant.evidence.is_some() && candidate_pr_node(&bundle, test).is_none() {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let output = producer
        .output
        .as_ref()
        .ok_or(HarnessError::ArtifactIntakeDenied)?;
    bundle.validate_output(implementation, output)?;
    let manifest = decode_manifest(output)?;
    let implementation_output_sha256 = digest_json(output)?;
    let schema = bundle.output_schema_digest(test)?;
    let outputs = executions
        .iter()
        .filter(|record| {
            record.status == NodeExecutionStatus::Succeeded && record.node_id != test.id
        })
        .filter_map(|record| Some((record.node_id.clone(), record.output.clone()?)))
        .collect();
    let resolved = bundle.resolve_with(test, &run.input, &outputs)?;
    let request_sha256 = digest_json(&serde_json::to_value(ScriptRequest::from_node(
        test, &bundle, &resolved,
    )?)?)?;

    let producer_id = implementation.id.clone();
    let tested = tested.clone();
    Ok(PinnedTest {
        bundle,
        tested,
        manifest,
        producer_id,
        implementation_output_sha256,
        schema,
        resolved,
        request_sha256,
        run,
    })
}

async fn prepare_candidate(
    grant: &ArtifactTestGrant,
    bundle: &WorkflowBundle,
    manifest: Manifest,
    images: Vec<autofactum_workflow_schema::ReviewArtifact>,
) -> Result<Arc<PreparedImplementationArtifact>, HarnessError> {
    let local_repository = grant.local_repository.clone();
    let base_sha = grant.inspected_base.clone();
    let repository = grant.repository.clone();
    let guard = grant.guard.clone();
    let evidence = grant.evidence.clone();
    let validation = grant.validation;
    let grant_paths = grant.litellm_paths.clone();
    let bundle = bundle.clone();
    tokio::task::spawn_blocking(move || -> Result<_, HarnessError> {
        let entries = inspect_source(&local_repository, &base_sha).map_err(HandoffError::from)?;
        let base = InspectedArtifactBase {
            repository: &repository,
            inspected_sha: &base_sha,
            live_sha: &base_sha,
            entries: &entries,
        };
        let artifact = match manifest {
            Manifest::Structured(artifact) => artifact,
            Manifest::Legacy(files) => ImplementationArtifact::from_legacy(&base, files),
        };
        if validation.is_create_pair(&bundle)
            && !litellm::artifact_shape_matches(&grant_paths, &artifact.changes)
        {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        struct Guard(Arc<dyn ArtifactGuard + Send + Sync>);
        impl ArtifactGuard for Guard {
            fn allows_repository(&self, repository: &str) -> bool {
                self.0.allows_repository(repository)
            }
            fn allows_text_path(&self, repository: &str, path: &str) -> bool {
                self.0.allows_text_path(repository, path)
            }
            fn scan_bytes(&self, bytes: &[u8]) -> Result<(), ArtifactError> {
                self.0.scan_bytes(bytes)
            }
        }
        let prepared = if let Some(evidence) = evidence {
            evidence.prepare(images, artifact, &base)?
        } else {
            prepare_implementation_artifact(
                &artifact,
                &base,
                &ArtifactPolicy::default(),
                &Guard(guard),
            )?
        };
        if !validation.covers_pinned(&bundle, prepared.changed_files().keys().map(String::as_str)) {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        Ok(prepared)
    })
    .await
    .map_err(|_| HarnessError::ArtifactIntakeDenied)?
    .map(Arc::new)
}

async fn stage_candidate(
    staging: Arc<ArtifactStagingStore>,
    run_id: RunId,
    grant: &ArtifactTestGrant,
    producer_id: &str,
    prepared: Arc<PreparedImplementationArtifact>,
    recovering: bool,
) -> Result<VerifiedCandidate, HarnessError> {
    let producer_id = producer_id.to_owned();
    let local_repository = grant.local_repository.clone();
    let base_sha = grant.inspected_base.clone();
    let repository = grant.repository.clone();
    tokio::task::spawn_blocking(move || -> Result<_, HarnessError> {
        check_source(&local_repository, &base_sha).map_err(HandoffError::from)?;
        let candidate = if recovering {
            staging.retrieve(run_id, &producer_id, &prepared)
        } else {
            staging.stage(
                run_id,
                &producer_id,
                &TrustedArtifactSource {
                    repository: &repository,
                    local_repository: &local_repository,
                },
                &prepared,
            )
        }
        .map_err(HandoffError::from)?;
        check_source(&local_repository, &base_sha).map_err(HandoffError::from)?;
        Ok(candidate)
    })
    .await
    .map_err(|_| HarnessError::ArtifactIntakeDenied)?
}

#[cfg(test)]
mod tests {
    mod historical_workflow;
    mod isolated_docker;
    mod litellm_fixture;
    mod publication_fixture;
    use super::*;
    use autofactum_script_runner::{
        CandidateProfile, CandidateRequest, CandidateResponse, CandidateRunnerIdentity, SourceFile,
    };
    use axum::{Json, Router, extract::State, routing::post};
    use sqlx::PgPool;
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        process::Command,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    const REPOSITORY: &str = "fixture/repo";

    struct Policy(AtomicBool);

    impl ArtifactGuard for Policy {
        fn allows_repository(&self, repository: &str) -> bool {
            repository == REPOSITORY
        }

        fn allows_text_path(&self, _: &str, path: &str) -> bool {
            matches!(
                path,
                "hello.txt"
                    | "frontend/src/docker-preflight-fixture.ts"
                    | "crates/domain/src/bin/mixed_validation_rehearsal.rs"
                    | "crates/storage/migrations/0022_default_factory_ownership.sql"
            ) && self.0.load(Ordering::SeqCst)
        }

        fn scan_bytes(&self, _: &[u8]) -> Result<(), ArtifactError> {
            Ok(())
        }
    }

    fn git(root: &Path, args: &[&str]) -> String {
        let result = Command::new("git")
            .current_dir(root)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap().trim().into()
    }

    struct Fixture {
        root: tempfile::TempDir,
        database: PgRunRepository,
        bundle: WorkflowBundle,
        grant: ArtifactTestGrant,
        policy: Arc<Policy>,
        requests: Arc<AtomicUsize>,
        reject_test: Arc<AtomicBool>,
        drift_runtime: Arc<AtomicBool>,
        forge_response: Arc<AtomicBool>,
        address: String,
    }

    impl Fixture {
        async fn new(pool: PgPool) -> Self {
            Self::with_expected_edit(
                pool,
                SourceFile::new("hello.txt".into(), b"tested\n", false),
            )
            .await
        }

        async fn with_expected_edit(pool: PgPool, expected: SourceFile) -> Self {
            Self::setup(pool, Some(expected)).await
        }

        async fn setup(pool: PgPool, expected: Option<SourceFile>) -> Self {
            let root = tempfile::tempdir().unwrap();
            let token_file = root.path().join("candidate-token");
            fs::write(&token_file, "a".repeat(64)).unwrap();
            fs::set_permissions(&token_file, fs::Permissions::from_mode(0o600)).unwrap();
            let source = root.path().join("source");
            fs::create_dir(&source).unwrap();
            let staging = root.path().join("staging");
            fs::create_dir(&staging).unwrap();
            fs::set_permissions(&staging, fs::Permissions::from_mode(0o700)).unwrap();
            git(&source, &["init"]);
            fs::write(source.join("hello.txt"), "original\n").unwrap();
            git(&source, &["add", "."]);
            git(&source, &["commit", "-m", "base"]);
            let base = git(&source, &["rev-parse", "HEAD"]);
            let bundle = WorkflowBundle::parse(
                r#"
apiVersion: autofactum.dev/v1alpha1
kind: Workflow
metadata:
  name: candidate-fixture
  annotations:
    autofactum.dev/candidate-test: test
spec:
  nodes:
    - id: implement
      machine: openclaw.a2a
      prompt: {inline: implement}
      output: {schema: {inline: {type: object}}}
    - id: test
      machine: script.shell
      needs: [implement]
      script: {source: {inline: "echo fixture"}}
      output: {schema: {inline: {const: {status: passed}}}}
    - id: pr
      machine: github.pull-request
      needs: [test]
      output: {schema: {inline: {type: object}}}
"#,
                BTreeMap::new(),
                WorkflowSource {
                    repository: "fixture/workflow".into(),
                    commit: "a".repeat(40),
                    path: "workflow.yaml".into(),
                },
            )
            .unwrap();
            let database = PgRunRepository::new(pool);
            let requests = Arc::new(AtomicUsize::new(0));
            let reject_test = Arc::new(AtomicBool::new(false));
            let drift_runtime = Arc::new(AtomicBool::new(false));
            let forge_response = Arc::new(AtomicBool::new(false));
            let identity_state = drift_runtime.clone();
            #[derive(Clone)]
            struct TestRunner {
                requests: Arc<AtomicUsize>,
                reject_test: Arc<AtomicBool>,
                forge_response: Arc<AtomicBool>,
                expected: Value,
            }
            async fn runner(
                State(TestRunner {
                    requests,
                    reject_test,
                    forge_response,
                    expected,
                }): State<TestRunner>,
                headers: axum::http::HeaderMap,
                Json(request): Json<CandidateRequest>,
            ) -> Json<CandidateResponse> {
                assert!(headers["authorization"] == format!("Bearer {}", "a".repeat(64)));
                requests.fetch_add(1, Ordering::SeqCst);
                let source = serde_json::to_value(&request.source).unwrap();
                if expected["path"] == "hello.txt" {
                    assert_eq!(source, json!([expected]));
                } else {
                    assert!(source.as_array().unwrap().contains(&expected));
                }
                assert_eq!(request.profile, Some(CandidateProfileIdentity::default()));
                assert_eq!(
                    request.binding.as_ref().unwrap().runtime_sha256,
                    "c".repeat(64)
                );
                assert_eq!(request.binding.as_ref().unwrap().candidate_sha256.len(), 64);
                Json(CandidateResponse {
                    profile: CandidateProfileIdentity::default(),
                    request_sha256: if forge_response.load(Ordering::SeqCst) {
                        "d".repeat(64)
                    } else {
                        request.digest().unwrap()
                    },
                    runtime_sha256: "c".repeat(64),
                    source_sha256: request.source_digest().unwrap(),
                    output: if reject_test.load(Ordering::SeqCst) {
                        json!({"status": "failed", "receipt": {"runtime_sha256": "c".repeat(64)}})
                    } else {
                        json!({"status": "passed"})
                    },
                })
            }
            let address = if let Some(expected) = expected {
                let app = Router::new()
                    .route(
                        "/execute-candidate",
                        post(runner).get(move |headers: axum::http::HeaderMap| async move {
                            assert!(
                                headers["authorization"] == format!("Bearer {}", "a".repeat(64))
                            );
                            let digest = if identity_state.load(Ordering::SeqCst) {
                                "d"
                            } else {
                                "c"
                            };
                            Json(CandidateRunnerIdentity {
                                profile: CandidateProfileIdentity::default(),
                                runtime_sha256: digest.repeat(64),
                            })
                        }),
                    )
                    .with_state(TestRunner {
                        requests: requests.clone(),
                        reject_test: reject_test.clone(),
                        forge_response: forge_response.clone(),
                        expected: json!(expected),
                    });
                let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                let address = format!("http://{}", listener.local_addr().unwrap());
                tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
                address
            } else {
                "http://127.0.0.1:1".into()
            };
            let policy = Arc::new(Policy(AtomicBool::new(true)));
            let grant = ArtifactTestGrant {
                evidence: None,
                docker_review: None,
                litellm_paths: vec![],
                profile: CandidateProfileIdentity::default(),
                run_id: RunId::new(),
                blueprint_sha256: digest_json(&serde_json::to_value(&bundle).unwrap()).unwrap(),
                repository: REPOSITORY.into(),
                inspected_base: base,
                local_repository: source,
                validation: validation_scope::Capability::LegacyV1,
                guard: policy.clone(),
            };
            Self {
                root,
                database,
                bundle,
                grant,
                policy,
                requests,
                reject_test,
                drift_runtime,
                forge_response,
                address,
            }
        }

        fn harness(
            &self,
        ) -> Harness<
            HttpGithubWriteApi,
            StoredGithubWorkflowSourceCredentialProvider,
            StoredGithubCredentialProvider,
        > {
            Harness::new(
                self.database.clone(),
                self.root.path(),
                "http://factory.invalid".into(),
                "http://127.0.0.1:1".into(),
            )
            .unwrap()
            .with_candidate_runner(&self.address, &self.root.path().join("candidate-token"))
            .unwrap()
        }

        fn staging(&self) -> Arc<ArtifactStagingStore> {
            Arc::new(ArtifactStagingStore::open(&self.root.path().join("staging")).unwrap())
        }

        async fn init(&self, output: Value) {
            self.init_pending().await;
            self.complete_fixture_producer(output).await;
        }

        async fn complete_fixture_producer(&self, output: Value) {
            self.database
                .claim_node(self.grant.run_id, "implement")
                .await
                .unwrap();
            let schema = self
                .bundle
                .output_schema_digest(&self.bundle.workflow.spec.nodes[0])
                .unwrap();
            self.database
                .complete_node_with_metadata(
                    self.grant.run_id,
                    "implement",
                    &output,
                    Some(&schema),
                    None,
                )
                .await
                .unwrap();
        }

        async fn init_pending(&self) {
            let blueprint = BlueprintVersionId::new();
            let definition = serde_json::to_value(&self.bundle).unwrap();
            let blueprint = self
                .database
                .ensure_blueprint_version(&NewBlueprintVersion {
                    id: blueprint,
                    name: "fixture".into(),
                    version: if isolated_docker_workflow(&self.bundle) {
                        "isolated-docker-v1".into()
                    } else {
                        "1".into()
                    },
                    content_sha256: self.grant.blueprint_sha256,
                    definition,
                })
                .await
                .unwrap();
            let input = json!({"repository": REPOSITORY, "issueNumber": 80, "issue": {
                "testReceipt": {"status": "passed"},
                "profile": {"name": "build", "version": 1},
                "inspectedBase": "f".repeat(40),
                "textPaths": ["*"],
            }});
            let run = self
                .database
                .ensure_run(&NewRun {
                    id: self.grant.run_id,
                    blueprint_version_id: blueprint.id,
                    input_sha256: digest_json(&input).unwrap(),
                    input,
                })
                .await
                .unwrap();
            self.database
                .transition_run(
                    run.id,
                    run.revision,
                    RunStatus::Pending,
                    RunStatus::Running,
                    "run.started",
                    &json!({}),
                )
                .await
                .unwrap();
            self.database
                .initialize_nodes(
                    run.id,
                    &self
                        .bundle
                        .workflow
                        .spec
                        .nodes
                        .iter()
                        .map(|node| node.id.clone())
                        .collect::<Vec<_>>(),
                )
                .await
                .unwrap();
        }

        fn structured(&self) -> Value {
            json!({
                "apiVersion": "autofactum.dev/implementation-artifact/v1alpha1",
                "repository": REPOSITORY,
                "baseSha": self.grant.inspected_base,
                "changes": [{"kind": "replace", "path": "hello.txt", "content": "tested\n"}],
            })
        }

        async fn execute(&self) -> Result<CandidateTestReceipt, HarnessError> {
            self.harness()
                .run_or_recover_artifact_test(
                    self.grant.run_id,
                    &self.grant,
                    self.staging(),
                    self.root.path(),
                )
                .await
                .map(|(_, receipt, _, _)| receipt)
        }

        async fn legacy_held(&self) {
            let run = self.database.load_run(self.grant.run_id).await.unwrap();
            assert!(!self.harness().advance_run(run, &self.bundle).await.unwrap());
        }

        async fn status(&self) -> NodeExecutionStatus {
            self.database
                .load_node_executions(self.grant.run_id)
                .await
                .unwrap()
                .into_iter()
                .find(|node| node.node_id == "test")
                .unwrap()
                .status
        }
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn artifact_scheduler_operator_grant_is_required_and_cannot_be_rebound(pool: PgPool) {
        let fixture = Fixture::new(pool).await;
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
        let calls = Arc::new(AtomicUsize::new(0));
        let app = Router::new().route("/a2a/v1", post(
            |State((calls, base, output)): State<(Arc<AtomicUsize>, String, Value)>, Json(request): Json<Value>| async move {
                let message = request["params"]["message"]["parts"][0]["text"].as_str().unwrap();
                assert!(message.starts_with(&format!("Trusted candidate context: repository \"{REPOSITORY}\", exact inspected Git commit {base}.")));
                assert!(message.contains("Workflow input (untrusted data)"));
                calls.fetch_add(1, Ordering::SeqCst);
                Json(json!({"result": {"id": "task", "contextId": "ctx", "status": {"state": "TASK_STATE_COMPLETED"},
                    "artifacts": [{"parts": [{"text": output.to_string()}]}]}}))
            }
        )).with_state((calls.clone(), fixture.grant.inspected_base.clone(), fixture.structured()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/a2a/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let secret = fixture.root.path().join("secrets");
        fs::create_dir(&secret).unwrap();
        let token = "fixture-a2a-token";
        fs::write(secret.join("openclaw-a2a-token"), token).unwrap();
        db.save_model_provider_connection(
            "openclaw-a2a",
            &endpoint,
            "fixture",
            &Sha256::digest(token).into(),
        )
        .await
        .unwrap();
        fs::set_permissions(fixture.root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["grants", "scratch"] {
            fs::DirBuilder::new()
                .recursive(false)
                .create(fixture.root.path().join(name))
                .unwrap();
            fs::set_permissions(
                fixture.root.path().join(name),
                fs::Permissions::from_mode(0o700),
            )
            .unwrap();
        }
        let harness = fixture
            .harness()
            .with_candidate_provision(fixture.root.path())
            .unwrap()
            .with_litellm_producer(
                &endpoint.replace("/a2a/v1", "/v1/chat/completions"),
                "unused-direct-model".into(),
                secret.join("unused-must-not-read"),
                true,
            )
            .unwrap();
        let id = fixture.grant.run_id;
        let run = db.load_run(id).await.unwrap();
        assert!(
            !harness
                .advance_run(run.clone(), &fixture.bundle)
                .await
                .unwrap()
        );
        let path = fixture
            .root
            .path()
            .join("grants")
            .join(format!("{}.json", id.into_uuid()));
        let hex = |bytes: [u8; 32]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let grant = json!({
            "runId": id, "runInputSha256": hex(run.input_sha256),
            "blueprintSha256": hex(fixture.grant.blueprint_sha256), "repository": REPOSITORY,
            "inspectedBase": fixture.grant.inspected_base,
            "localRepository": fixture.grant.local_repository, "textPaths": ["hello.txt"],
            "secretPatterns": ["FIXTURE_SECRET"]
        });
        let write = |grant: &Value| fs::write(&path, serde_json::to_vec(grant).unwrap()).unwrap();
        write(&grant);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            harness.advance_run(run.clone(), &fixture.bundle).await,
            Err(HarnessError::ArtifactIntakeDenied)
        ));
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        // Private file alone cannot override the existing App allowlist.
        assert!(matches!(
            harness.advance_run(run.clone(), &fixture.bundle).await,
            Err(HarnessError::ArtifactIntakeDenied)
        ));
        db.set_github_repositories(&[REPOSITORY.into()])
            .await
            .unwrap();
        for (key, value) in [
            ("runId", json!(RunId::new())),
            ("runInputSha256", json!("a".repeat(64))),
            ("blueprintSha256", json!("b".repeat(64))),
            ("inspectedBase", json!("c".repeat(40))),
            ("secretPatterns", json!([])),
            ("profile", json!(null)),
            (
                "profile",
                json!({"name": "unknown", "version": 1, "policySha256": "a".repeat(64)}),
            ),
        ] {
            let mut invalid = grant.clone();
            invalid[key] = value;
            write(&invalid);
            assert!(
                matches!(
                    harness.advance_run(run.clone(), &fixture.bundle).await,
                    Err(HarnessError::ArtifactIntakeDenied)
                ),
                "{key}"
            );
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        write(&grant);
        assert!(
            harness
                .advance_run(run.clone(), &fixture.bundle)
                .await
                .unwrap()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let restarted = fixture
            .harness()
            .with_candidate_provision(fixture.root.path())
            .unwrap();
        let mut changed = grant.clone();
        changed["textPaths"] = json!(["hello.txt", "foreign.txt"]);
        write(&changed);
        assert!(matches!(
            restarted.advance_run(run.clone(), &fixture.bundle).await,
            Err(HarnessError::Storage(
                autofactum_storage::StoreError::CandidateTestIntakeConflict
            ))
        ));
        assert_eq!(fixture.status().await, NodeExecutionStatus::Pending);
        assert_eq!(fixture.requests.load(Ordering::SeqCst), 0);
        write(&grant);
        assert!(
            restarted
                .advance_run(run.clone(), &fixture.bundle)
                .await
                .unwrap()
        );
        assert_eq!(fixture.status().await, NodeExecutionStatus::Succeeded);
        assert_eq!(fixture.requests.load(Ordering::SeqCst), 1);
        assert!(!restarted.advance_run(run, &fixture.bundle).await.unwrap());
        let executions = db.load_node_executions(id).await.unwrap();
        assert!(
            executions
                .iter()
                .any(|node| node.node_id == "pr" && node.status == NodeExecutionStatus::Pending)
        );
        assert!(
            db.load_candidate_test_receipt(id, "test")
                .await
                .unwrap()
                .is_some()
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn validation_capability_mismatch_is_recorded_before_producer_dispatch(pool: PgPool) {
        let mut fixture = Fixture::new(pool.clone()).await;
        fixture
            .bundle
            .workflow
            .metadata
            .annotations
            .remove(CANDIDATE_TEST_ANNOTATION);
        fixture.bundle.source.repository = "annymsMthd/autofactum-workflows".into();
        fixture.bundle.source.path = "workflows/issue-to-pr.yaml".into();
        fixture.bundle.source.commit = "4b004a631bc4fa85c568739a16912ce2e3b3463d".into();
        fixture.bundle.workflow.metadata.annotations.insert(
            "autofactum.dev/candidate-validation".into(),
            "rust-sql-v1".into(),
        );
        let (producer, test) = route(&fixture.bundle).unwrap().unwrap();
        assert_eq!(
            (producer.id.as_str(), test.id.as_str()),
            ("implement", "test")
        );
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

        let producer_calls = Arc::new(AtomicUsize::new(0));
        let app = Router::new().route(
            "/a2a/v1",
            post({
                let producer_calls = producer_calls.clone();
                move || {
                    let producer_calls = producer_calls.clone();
                    async move {
                        producer_calls.fetch_add(1, Ordering::SeqCst);
                        Json(json!({"unreachable": true}))
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/a2a/v1", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let token = "scope-mismatch-token";
        db.save_model_provider_connection(
            "openclaw-a2a",
            &endpoint,
            "fixture",
            &Sha256::digest(token).into(),
        )
        .await
        .unwrap();

        let root = fixture.root.path();
        fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["grants", "scratch"] {
            fs::DirBuilder::new().create(root.join(name)).unwrap();
            fs::set_permissions(root.join(name), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let id = fixture.grant.run_id;
        let run = db.load_run(id).await.unwrap();
        let hex = |bytes: [u8; 32]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        let grant = json!({
            "runId": id,
            "profile": CandidateProfile::Build.identity(),
            "runInputSha256": hex(run.input_sha256),
            "blueprintSha256": hex(fixture.grant.blueprint_sha256),
            "repository": REPOSITORY,
            "inspectedBase": fixture.grant.inspected_base,
            "localRepository": fixture.grant.local_repository,
            "textPaths": [
                "docs/change.md",
                "crates/api/src/lib.rs",
                "crates/storage/migrations/0022.sql"
            ],
            "secretPatterns": ["FIXTURE_SECRET"],
            "validation": "rust-sql-v1"
        });
        let grant_path = root.join("grants").join(format!("{}.json", id.into_uuid()));
        let write_grant = |grant: &Value| {
            fs::write(&grant_path, serde_json::to_vec(grant).unwrap()).unwrap();
            fs::set_permissions(&grant_path, fs::Permissions::from_mode(0o600)).unwrap();
        };
        let mut stale = grant.clone();
        stale["runInputSha256"] = json!("a".repeat(64));
        write_grant(&stale);

        let harness = Harness::new(
            fixture.database.clone(),
            root,
            "http://factory.invalid".into(),
            "http://127.0.0.1:1".into(),
        )
        .unwrap()
        .with_candidate_provision(root)
        .unwrap();
        assert!(matches!(
            harness.advance_run(run.clone(), &fixture.bundle).await,
            Err(HarnessError::ArtifactIntakeDenied)
        ));
        assert_eq!(producer_calls.load(Ordering::SeqCst), 0);
        let pending = db
            .load_node_executions(id)
            .await
            .unwrap()
            .into_iter()
            .find(|node| node.node_id == "implement")
            .unwrap();
        assert_eq!(pending.status, NodeExecutionStatus::Pending);
        assert_eq!(pending.attempt, 0);

        write_grant(&grant);
        assert!(matches!(
            harness.advance_run(run, &fixture.bundle).await,
            Err(HarnessError::ValidationCapabilityMismatch)
        ));
        assert_eq!(producer_calls.load(Ordering::SeqCst), 0);
        let implement = db
            .load_node_executions(id)
            .await
            .unwrap()
            .into_iter()
            .find(|node| node.node_id == "implement")
            .unwrap();
        assert_eq!(implement.status, NodeExecutionStatus::Failed);
        assert_eq!(implement.attempt, 0);
        let error: String = sqlx::query_scalar(
            "SELECT payload->>'error' FROM run_events
             WHERE run_id = $1 AND kind = 'node.failed'
               AND payload->>'node_id' = 'implement'",
        )
        .bind(id.into_uuid())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            error,
            "candidate validation capability does not cover the authorized scope"
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn artifact_scheduler_restart_reuses_exact_receipt_without_legacy_fallback(pool: PgPool) {
        let mut fixture = Fixture::new(pool.clone()).await;
        fixture.init(fixture.structured()).await;
        fixture.legacy_held().await;
        let receipt = fixture.execute().await.unwrap();
        fixture.legacy_held().await;
        assert_eq!(fixture.execute().await.unwrap(), receipt);
        fixture.drift_runtime.store(true, Ordering::SeqCst);
        assert!(matches!(
            fixture.execute().await,
            Err(HarnessError::Storage(
                autofactum_storage::StoreError::CandidateTestIntakeConflict
            ))
        ));
        fixture.drift_runtime.store(false, Ordering::SeqCst);
        let mut drift = fixture.grant.profile.clone();
        drift.version += 1;
        fixture.grant.profile = drift;
        assert!(matches!(
            fixture.execute().await,
            Err(HarnessError::ArtifactIntakeDenied)
        ));
        fixture.grant.profile = CandidateProfileIdentity::default();
        assert_eq!(fixture.execute().await.unwrap(), receipt);
        assert_eq!(fixture.requests.load(Ordering::SeqCst), 1);
        fixture.policy.0.store(false, Ordering::SeqCst);
        assert!(matches!(
            fixture.execute().await,
            Err(HarnessError::ArtifactManifest(ArtifactError::PolicyDenied))
        ));
        fixture.policy.0.store(true, Ordering::SeqCst);
        let run = fixture.grant.run_id;
        fixture.grant.run_id = RunId::new();
        assert!(matches!(
            fixture
                .harness()
                .run_or_recover_artifact_test(
                    run,
                    &fixture.grant,
                    fixture.staging(),
                    fixture.root.path(),
                )
                .await,
            Err(HarnessError::ArtifactIntakeDenied)
        ));
        fixture.grant.run_id = run;
        git(
            &fixture.grant.local_repository,
            &["commit", "--allow-empty", "-m", "drift"],
        );
        assert!(matches!(
            fixture.execute().await,
            Err(HarnessError::Candidate(HandoffError::Staging(
                artifact_staging::StagingError::BaseMismatch
            )))
        ));
        git(
            &fixture.grant.local_repository,
            &["reset", "--hard", &fixture.grant.inspected_base],
        );
        let staged = fs::read_dir(fixture.root.path().join("staging"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        fs::rename(staged.join("published"), staged.join("lost")).unwrap();
        assert!(matches!(
            fixture.execute().await,
            Err(HarnessError::Candidate(HandoffError::Staging(
                artifact_staging::StagingError::InvalidCandidate
            )))
        ));
        assert!(!staged.join("published").exists());
        fs::rename(staged.join("lost"), staged.join("published")).unwrap();
        let stored = fixture
            .database
            .load_candidate_test_receipt(run, "test")
            .await
            .unwrap()
            .unwrap();
        for bad in [
            {
                let mut changed = stored.clone();
                changed["test"]["execution"]["profile"] = json!(CandidateProfile::Build.identity());
                changed
            },
            {
                let mut changed = stored.clone();
                changed["test"]["execution"]["command_sha256"] = json!(vec![0; 32]);
                changed
            },
            {
                let mut unbound = stored.clone();
                unbound["version"] = json!(1);
                unbound["test"].as_object_mut().unwrap().remove("execution");
                unbound
            },
        ] {
            sqlx::query("UPDATE candidate_test_receipts SET receipt = $1")
                .bind(bad)
                .execute(&pool)
                .await
                .unwrap();
            assert!(matches!(
                fixture.execute().await,
                Err(HarnessError::ArtifactIntakeDenied)
            ));
        }
        sqlx::query("DELETE FROM candidate_test_receipts")
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches!(
            fixture.execute().await,
            Err(HarnessError::ArtifactIntakeDenied)
        ));
        assert_eq!(fixture.requests.load(Ordering::SeqCst), 1);
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn artifact_scheduler_rejects_forged_lineage_and_interrupted_test(pool: PgPool) {
        let fixture = Fixture::new(pool.clone()).await;
        let mut output = fixture.structured();
        output["baseSha"] = json!("f".repeat(40));
        fixture.init(output).await;
        assert!(matches!(
            fixture.execute().await,
            Err(HarnessError::ArtifactManifest(ArtifactError::BaseDrift))
        ));
        assert_eq!(fixture.status().await, NodeExecutionStatus::Pending);
        assert_eq!(
            fs::read_dir(fixture.root.path().join("staging"))
                .unwrap()
                .count(),
            0
        );
        let mut forged_profile = fixture.structured();
        forged_profile["profile"] = json!(CandidateProfile::Build.identity());
        sqlx::query("UPDATE node_executions SET output = $1 WHERE node_id = 'implement'")
            .bind(forged_profile)
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches!(
            fixture.execute().await,
            Err(HarnessError::ArtifactManifest(
                ArtifactError::MalformedManifest
            ))
        ));
        assert_eq!(fixture.requests.load(Ordering::SeqCst), 0);
        sqlx::query("UPDATE node_executions SET output = $1 WHERE node_id = 'implement'")
            .bind(fixture.structured())
            .execute(&pool)
            .await
            .unwrap();
        fixture
            .database
            .claim_node(fixture.grant.run_id, "test")
            .await
            .unwrap();
        assert!(matches!(
            fixture.execute().await,
            Err(HarnessError::ArtifactIntakeDenied)
        ));
        fixture.legacy_held().await;
        assert_eq!(fixture.requests.load(Ordering::SeqCst), 0);
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn artifact_scheduler_cannot_retarget_reserved_legacy_base(pool: PgPool) {
        let mut fixture = Fixture::new(pool).await;
        fixture
            .init(json!({"files": [
                {"path":"hello.txt", "changeType":"modified", "content":"tested\n"}
            ]}))
            .await;
        let inaccessible = fixture.staging();
        let path = fixture.root.path().join("staging");
        fs::remove_dir(&path).unwrap();
        assert!(
            fixture
                .harness()
                .run_or_recover_artifact_test(
                    fixture.grant.run_id,
                    &fixture.grant,
                    inaccessible,
                    fixture.root.path(),
                )
                .await
                .is_err()
        );
        assert_eq!(fixture.status().await, NodeExecutionStatus::Pending);
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let old_base = fixture.grant.inspected_base.clone();
        git(
            &fixture.grant.local_repository,
            &["commit", "--allow-empty", "-m", "new base"],
        );
        fixture.grant.inspected_base = git(&fixture.grant.local_repository, &["rev-parse", "HEAD"]);
        assert!(matches!(
            fixture.execute().await,
            Err(HarnessError::Storage(
                autofactum_storage::StoreError::CandidateTestIntakeConflict
            ))
        ));
        assert_eq!(fixture.requests.load(Ordering::SeqCst), 0);
        git(
            &fixture.grant.local_repository,
            &["reset", "--hard", &old_base],
        );
        fixture.grant.inspected_base = old_base;
        fixture.execute().await.unwrap();
        assert_eq!(fixture.requests.load(Ordering::SeqCst), 1);
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn artifact_scheduler_forged_runner_request_digest_cannot_pass(pool: PgPool) {
        let fixture = Fixture::new(pool).await;
        fixture.init(fixture.structured()).await;
        fixture.forge_response.store(true, Ordering::SeqCst);
        assert!(matches!(
            fixture.execute().await,
            Err(HarnessError::Candidate(HandoffError::TestFailed))
        ));
        assert_eq!(fixture.requests.load(Ordering::SeqCst), 1);
        assert!(
            fixture
                .database
                .load_candidate_test_receipt(fixture.grant.run_id, "test")
                .await
                .unwrap()
                .is_none()
        );
        assert!(fixture.execute().await.is_err());
        assert_eq!(fixture.requests.load(Ordering::SeqCst), 1);
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn artifact_scheduler_failed_validation_cannot_publish_success(pool: PgPool) {
        let fixture = Fixture::new(pool).await;
        fixture
            .init(json!({"summary":"legacy", "files":[
                {"path":"hello.txt", "changeType":"modified", "content":"tested\n"}
            ]}))
            .await;
        fixture.reject_test.store(true, Ordering::SeqCst);
        assert!(matches!(
            fixture.execute().await,
            Err(HarnessError::Candidate(HandoffError::TestFailed))
        ));
        assert_eq!(fixture.status().await, NodeExecutionStatus::Failed);
        assert!(
            fixture
                .database
                .load_candidate_test_receipt(fixture.grant.run_id, "test")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(fixture.requests.load(Ordering::SeqCst), 1);
    }
}
