//! One-shot operator reconciliation for an exact, offline-only test node.
use super::*;
use crate::offline_docker::{
    DockerHandoffDenied, OfflineDockerGrant, OfflineDockerProfile, OfflineDockerScheduler,
    OfflineDockerState, OfflineDockerTask,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

pub(super) struct IsolatedDockerTest<'a> {
    pub slot: &'a Path,
    pub grant_id: Uuid,
    pub profile: OfflineDockerProfile,
    pub source_grant: Option<provision::SourceGrantBinding>,
    pub verify_only: bool,
}

/// Reconciliation outcome and the verified staging key for operator dispatch.
pub struct IsolatedDockerReconciliation {
    pub state: OfflineDockerState,
    pub staging_key: String,
    pub(super) capture: Option<VerifiedCapture>,
    tested_candidate: Option<(VerifiedCandidate, CandidateTestReceipt)>,
    proposed_grant: Option<OfflineDockerGrant>,
}

pub(super) struct VerifiedCapture {
    pub repository: String,
    pub base: String,
    pub tree: String,
    pub output: [u8; 32],
    pub grant_binding: [u8; 32],
    pub receipt_digest: [u8; 32],
    pub bytes: Vec<u8>,
}

/// Trusted local configuration. This does not confer evidence authority.
#[derive(Clone)]
pub struct OfflineDockerEvidenceConfig {
    pub root: PathBuf,
    pub tesseract: PathBuf,
    pub tessdata: PathBuf,
}

/// Reconcile one previously prepared Run. Never drives a producer, runner,
/// publication, approval, or Run-level transition.
pub async fn reconcile_isolated_docker_run(
    repository: PgRunRepository,
    root: &Path,
    run_id: RunId,
    slot: &Path,
    grant_id: Uuid,
    profile: OfflineDockerProfile,
    evidence: Option<OfflineDockerEvidenceConfig>,
) -> Result<IsolatedDockerReconciliation, HarnessError> {
    reconcile_operator_run(
        repository, root, run_id, slot, grant_id, profile, evidence, false,
    )
    .await
}

pub async fn reconcile_docker_review_run(
    repository: PgRunRepository,
    root: &Path,
    run_id: RunId,
    slot: &Path,
    grant_id: Uuid,
    evidence: OfflineDockerEvidenceConfig,
) -> Result<IsolatedDockerReconciliation, HarnessError> {
    reconcile_operator_run(
        repository,
        root,
        run_id,
        slot,
        grant_id,
        OfflineDockerProfile::BrowserEvidence,
        Some(evidence),
        true,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn reconcile_operator_run(
    repository: PgRunRepository,
    root: &Path,
    run_id: RunId,
    slot: &Path,
    grant_id: Uuid,
    profile: OfflineDockerProfile,
    evidence: Option<OfflineDockerEvidenceConfig>,
    review: bool,
) -> Result<IsolatedDockerReconciliation, HarnessError> {
    if (profile == OfflineDockerProfile::BrowserEvidence) != evidence.is_some() {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let mut provision = CandidateProvision::open(root)?;
    if let Some(evidence) = evidence {
        provision.configure_evidence(&evidence.root, evidence.tesseract, evidence.tessdata)?;
    }
    if review {
        let (bundle, grant, binding) =
            load_review_grant(&repository, &provision, run_id, slot, grant_id).await?;
        return reconcile_review(
            &repository,
            &provision,
            &bundle,
            &grant,
            binding,
            false,
            RunStatus::Running,
        )
        .await;
    }
    reconcile_with_provision(
        &repository,
        &provision,
        run_id,
        slot,
        grant_id,
        profile,
        false,
    )
    .await
}

async fn load_review_grant(
    repository: &PgRunRepository,
    provision: &CandidateProvision,
    run_id: RunId,
    slot: &Path,
    grant_id: Uuid,
) -> Result<(WorkflowBundle, ArtifactTestGrant, [u8; 32]), HarnessError> {
    let run = repository.load_run(run_id).await?;
    let pinned = repository
        .load_blueprint_version(run.blueprint_version_id)
        .await?;
    if digest_json(&pinned.definition)? != pinned.content_sha256 {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let bundle: WorkflowBundle = serde_json::from_value(pinned.definition)?;
    bundle.validate()?;
    let (grant, binding) = provision
        .grant(repository, &run, &bundle, false)
        .await?
        .ok_or(HarnessError::ArtifactIntakeDenied)?;
    let docker = grant
        .docker_review
        .as_ref()
        .ok_or(HarnessError::ArtifactIntakeDenied)?;
    if docker.slot != slot || docker.grant_id != grant_id {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    Ok((bundle, grant, binding))
}

/// Derive the operator's exact grant proposal from the normal producer's
/// durable output. This does not write a slot grant, request, or test receipt.
pub async fn describe_docker_review_run(
    repository: PgRunRepository,
    root: &Path,
    run_id: RunId,
    slot: &Path,
    grant_id: Uuid,
    evidence: OfflineDockerEvidenceConfig,
) -> Result<OfflineDockerGrant, HarnessError> {
    let mut provision = CandidateProvision::open(root)?;
    provision.configure_evidence(&evidence.root, evidence.tesseract, evidence.tessdata)?;
    let (_, grant, binding) =
        load_review_grant(&repository, &provision, run_id, slot, grant_id).await?;
    OfflineDockerScheduler::open(slot).map_err(denied)?;
    if !grant
        .evidence
        .as_ref()
        .is_some_and(|evidence| evidence.allows_offline_capture(slot))
        || std::fs::read_dir(slot)
            .map_err(|_| HarnessError::ArtifactIntakeDenied)?
            .next()
            .is_some()
    {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let pinned = inspect_artifact_test(&repository, run_id, &grant).await?;
    if pinned.tested.status != NodeExecutionStatus::Pending
        || repository
            .load_candidate_test_receipt(run_id, &pinned.tested.node_id)
            .await?
            .is_some()
    {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    repository
        .verify_candidate_test_intake(run_id, &pinned.producer_id, &binding)
        .await?;
    let text = ArtifactTestGrant {
        evidence: None,
        ..grant.clone()
    };
    let prepared = prepare_candidate(&text, &pinned.bundle, pinned.manifest, vec![]).await?;
    let candidate = stage_candidate(
        provision.staging.clone(),
        run_id,
        &text,
        &pinned.producer_id,
        prepared,
        false,
    )
    .await?;
    provision.source_grant_binding(run_id, binding).verify()?;
    let blueprint = grant
        .blueprint_sha256
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    OfflineDockerGrant::describe(
        &candidate,
        OfflineDockerTask {
            grant_id,
            blueprint_sha256: &blueprint,
            test_node: &pinned.tested.node_id,
            profile: OfflineDockerProfile::BrowserEvidence,
        },
    )
    .map_err(denied)
}

/// Propose the exact mixed profile grant in an empty, operator-private slot.
pub async fn describe_mixed_validation_run(
    repository: PgRunRepository,
    root: &Path,
    run_id: RunId,
    slot: &Path,
    grant_id: Uuid,
) -> Result<OfflineDockerGrant, HarnessError> {
    let provision = CandidateProvision::open(root)?;
    reconcile_with_provision_mode(
        &repository,
        &provision,
        run_id,
        slot,
        grant_id,
        OfflineDockerProfile::RustSql,
        false,
        true,
    )
    .await?
    .proposed_grant
    .ok_or(HarnessError::ArtifactIntakeDenied)
}

pub(super) async fn reconcile_with_provision(
    repository: &PgRunRepository,
    provision: &CandidateProvision,
    run_id: RunId,
    slot: &Path,
    grant_id: Uuid,
    profile: OfflineDockerProfile,
    verify_only: bool,
) -> Result<IsolatedDockerReconciliation, HarnessError> {
    reconcile_with_provision_mode(
        repository,
        provision,
        run_id,
        slot,
        grant_id,
        profile,
        verify_only,
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn reconcile_with_provision_mode(
    repository: &PgRunRepository,
    provision: &CandidateProvision,
    run_id: RunId,
    slot: &Path,
    grant_id: Uuid,
    profile: OfflineDockerProfile,
    verify_only: bool,
    describe: bool,
) -> Result<IsolatedDockerReconciliation, HarnessError> {
    let run = repository.load_run(run_id).await?;
    let pinned = repository
        .load_blueprint_version(run.blueprint_version_id)
        .await?;
    if (verify_only && profile != OfflineDockerProfile::BrowserEvidence)
        || grant_id.is_nil()
        || run.status != RunStatus::Running
        || digest_json(&pinned.definition)? != pinned.content_sha256
    {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let bundle: WorkflowBundle = serde_json::from_value(pinned.definition)?;
    bundle.validate()?;
    let Some((producer, test)) = route(&bundle)? else {
        return Err(HarnessError::ArtifactIntakeDenied);
    };
    let exact_publication = bundle.workflow.spec.nodes.len() == 3
        && publication::candidate_pr_node(&bundle, test).is_some();
    if bundle
        .workflow
        .metadata
        .annotations
        .get(ISOLATED_DOCKER_ANNOTATION)
        .map(String::as_str)
        != Some("v1")
        || (bundle.workflow.spec.nodes.len() != 2 && !exact_publication)
        || !producer.needs.is_empty()
    {
        return Err(HarnessError::ArtifactIntakeDenied);
    }

    if provision.overlaps_root(slot) {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let (grant, binding) = provision
        .grant(repository, &run, &bundle, false)
        .await?
        .ok_or(HarnessError::ArtifactIntakeDenied)?;
    repository
        .verify_candidate_test_intake(run_id, &producer.id, &binding)
        .await?;
    reconcile_isolated_docker_test_in_state(
        repository,
        &grant,
        provision.staging.clone(),
        IsolatedDockerTest {
            slot,
            grant_id,
            profile,
            source_grant: Some(provision.source_grant_binding(run_id, binding)),
            verify_only,
        },
        RunStatus::Running,
        describe,
    )
    .await
}

async fn reconcile_review(
    repository: &PgRunRepository,
    provision: &CandidateProvision,
    bundle: &WorkflowBundle,
    grant: &ArtifactTestGrant,
    binding: [u8; 32],
    verify_only: bool,
    required_status: RunStatus,
) -> Result<IsolatedDockerReconciliation, HarnessError> {
    let (producer, _) = route(bundle)?.ok_or(HarnessError::ArtifactIntakeDenied)?;
    let docker = grant
        .docker_review
        .as_ref()
        .ok_or(HarnessError::ArtifactIntakeDenied)?;
    repository
        .verify_candidate_test_intake(grant.run_id, &producer.id, &binding)
        .await?;
    reconcile_isolated_docker_test_in_state(
        repository,
        grant,
        provision.staging.clone(),
        IsolatedDockerTest {
            slot: &docker.slot,
            grant_id: docker.grant_id,
            profile: OfflineDockerProfile::BrowserEvidence,
            source_grant: Some(provision.source_grant_binding(grant.run_id, binding)),
            verify_only,
        },
        required_status,
        false,
    )
    .await
}

pub(super) async fn recover_docker_review(
    repository: &PgRunRepository,
    provision: &CandidateProvision,
    bundle: &WorkflowBundle,
    grant: &ArtifactTestGrant,
    binding: [u8; 32],
    required_status: RunStatus,
) -> Result<
    (
        VerifiedCandidate,
        CandidateTestReceipt,
        Arc<PreparedImplementationArtifact>,
    ),
    HarnessError,
> {
    let outcome = reconcile_review(
        repository,
        provision,
        bundle,
        grant,
        binding,
        true,
        required_status,
    )
    .await?;
    let (candidate, test) = outcome
        .tested_candidate
        .ok_or(HarnessError::ArtifactIntakeDenied)?;
    let capture = outcome.capture.ok_or(HarnessError::ArtifactIntakeDenied)?;
    let pinned =
        inspect_artifact_test_in_state(repository, grant.run_id, grant, required_status).await?;
    if capture.output != pinned.implementation_output_sha256 {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let image = autofactum_workflow_schema::ReviewArtifact {
        name: crate::offline_docker::SCREENSHOT_NAME.into(),
        media_type: "image/png".into(),
        sha256: format!("{:x}", Sha256::digest(&capture.bytes)),
        size_bytes: capture.bytes.len(),
        content_base64: {
            use base64::Engine;
            base64::engine::general_purpose::STANDARD.encode(capture.bytes)
        },
    };
    let prepared = prepare_candidate(grant, &pinned.bundle, pinned.manifest, vec![image]).await?;
    Ok((candidate, test, prepared))
}

pub(super) async fn recover_isolated_validation(
    repository: &PgRunRepository,
    provision: &CandidateProvision,
    bundle: &WorkflowBundle,
    grant: &ArtifactTestGrant,
    binding: [u8; 32],
    offline: &provision::IsolatedValidationGrant,
    required_status: RunStatus,
) -> Result<
    (
        VerifiedCandidate,
        CandidateTestReceipt,
        Arc<PreparedImplementationArtifact>,
    ),
    HarnessError,
> {
    let (producer, _) = route(bundle)?.ok_or(HarnessError::ArtifactIntakeDenied)?;
    repository
        .verify_candidate_test_intake(grant.run_id, &producer.id, &binding)
        .await?;
    let outcome = reconcile_isolated_docker_test_in_state(
        repository,
        grant,
        provision.staging.clone(),
        IsolatedDockerTest {
            slot: &offline.slot,
            grant_id: offline.grant_id,
            profile: OfflineDockerProfile::RustSql,
            source_grant: Some(provision.source_grant_binding(grant.run_id, binding)),
            verify_only: true,
        },
        required_status,
        false,
    )
    .await?;
    let (candidate, test) = outcome
        .tested_candidate
        .ok_or(HarnessError::ArtifactIntakeDenied)?;
    let pinned =
        inspect_artifact_test_in_state(repository, grant.run_id, grant, required_status).await?;
    let prepared = prepare_candidate(grant, &pinned.bundle, pinned.manifest, vec![]).await?;
    Ok((candidate, test, prepared))
}

/// Read-only inspection for the isolated certificate perimeter. Never stage,
/// dispatch, publish, or decide. Reconstruct the exact worker action rather
/// than serving a separately produced preview.
pub async fn inspect_docker_review(
    repository: &PgRunRepository,
    root: &Path,
    run_id: RunId,
    node: &str,
    expected: &[u8; 32],
    evidence: OfflineDockerEvidenceConfig,
    include_payload: bool,
) -> Result<Option<serde_json::Value>, HarnessError> {
    let mut provision = CandidateProvision::open(root)?;
    provision.configure_evidence(&evidence.root, evidence.tesseract, evidence.tessdata)?;
    let run = repository.load_run(run_id).await?;
    let pinned = repository
        .load_blueprint_version(run.blueprint_version_id)
        .await?;
    if digest_json(&pinned.definition)? != pinned.content_sha256 {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let bundle: WorkflowBundle = serde_json::from_value(pinned.definition)?;
    bundle.validate()?;
    let (_, test) = route(&bundle)?.ok_or(HarnessError::ArtifactIntakeDenied)?;
    let pr = publication::candidate_pr_node(&bundle, test)
        .filter(|pr| pr.id == node)
        .ok_or(HarnessError::ArtifactIntakeDenied)?;
    let (grant, binding) = provision
        .grant(repository, &run, &bundle, false)
        .await?
        .filter(|(grant, _)| grant.docker_review.is_some())
        .ok_or(HarnessError::ArtifactIntakeDenied)?;
    let (candidate, receipt, prepared) = recover_docker_review(
        repository,
        &provision,
        &bundle,
        &grant,
        binding,
        RunStatus::AwaitingApproval,
    )
    .await?;
    let (candidate, action) = publication::plan_candidate_pr(&run, pr, candidate, receipt).await?;
    if &action.approval_digest() != expected {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    if !include_payload {
        return Ok(None);
    }

    use base64::Engine;
    let image = prepared
        .review_artifacts()
        .first()
        .ok_or(HarnessError::ArtifactIntakeDenied)?;
    let proof = repository
        .load_candidate_test_receipt(run_id, &test.id)
        .await?
        .ok_or(HarnessError::ArtifactIntakeDenied)?;
    if !action.matches_docker_proof(&digest_json(&proof)?, image.sha256()) {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let diff = tokio::task::spawn_blocking(move || candidate.review_diff())
        .await
        .map_err(|_| HarnessError::ArtifactIntakeDenied)?
        .map_err(HandoffError::from)?;
    Ok(Some(json!({
        "runId": run_id.into_uuid(),
        "nodeId": node,
        "actionSha256": expected.iter().map(|b| format!("{b:02x}")).collect::<String>(),
        "repository": grant.repository,
        "baseSha": action.candidate().base_sha(),
        "treeSha": action.candidate().tree_sha(),
        "diff": diff,
        "test": {
            "nodeId": test.id,
            "result": "passed",
            "receiptSha256": digest_json(&proof)?.iter().map(|b| format!("{b:02x}")).collect::<String>(),
            "profile": proof["handoff"]["request"]["profile"],
        },
        "png": {
            "name": image.name(),
            "sha256": proof["handoff"]["screenshot"]["sha256"],
            "contentBase64": base64::engine::general_purpose::STANDARD.encode(image.bytes()),
        },
    })))
}

#[cfg(test)]
pub(super) async fn reconcile_isolated_docker_test(
    repository: &PgRunRepository,
    grant: &ArtifactTestGrant,
    staging: Arc<ArtifactStagingStore>,
    config: IsolatedDockerTest<'_>,
) -> Result<IsolatedDockerReconciliation, HarnessError> {
    reconcile_isolated_docker_test_in_state(
        repository,
        grant,
        staging,
        config,
        RunStatus::Running,
        false,
    )
    .await
}

async fn reconcile_isolated_docker_test_in_state(
    repository: &PgRunRepository,
    grant: &ArtifactTestGrant,
    staging: Arc<ArtifactStagingStore>,
    config: IsolatedDockerTest<'_>,
    required_status: RunStatus,
    describe: bool,
) -> Result<IsolatedDockerReconciliation, HarnessError> {
    // Only recovery may read a completed test while the Run waits for review.
    if required_status == RunStatus::AwaitingApproval && !config.verify_only {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let run_id = grant.run_id;
    // The staged candidate is text-only. Never read the live manual intake
    // sidecar or include a browser-produced image in Git or a build bind.
    let text_grant = ArtifactTestGrant {
        evidence: None,
        ..grant.clone()
    };
    let PinnedTest {
        bundle,
        tested,
        manifest,
        producer_id,
        implementation_output_sha256,
        schema,
        request_sha256,
        run,
        ..
    } = inspect_artifact_test_in_state(repository, run_id, &text_grant, required_status).await?;
    let (_, test) = route(&bundle)?.ok_or(HarnessError::ArtifactIntakeDenied)?;
    // Only the separately authorized same-Run route can unlock a PR.
    let review = docker_review_workflow(&bundle);
    let exact_publication = bundle.workflow.spec.nodes.len() == 3
        && publication::candidate_pr_node(&bundle, test).is_some();
    let capture = config.profile == OfflineDockerProfile::BrowserEvidence;
    if (config.profile == OfflineDockerProfile::RustSql)
        != (grant.validation == validation_scope::Capability::RustSqlV1)
        || (config.profile == OfflineDockerProfile::RustSql
            && (!isolated_docker_workflow(&bundle)
                || review
                || !grant.validation.profile_matches(&grant.profile)
                || config.slot.starts_with(&grant.local_repository)
                || grant.local_repository.starts_with(config.slot)))
        || review != grant.docker_review.is_some()
        || (review && (!capture || config.source_grant.is_none()))
        || (!review && bundle.workflow.spec.nodes.len() != 2 && !exact_publication)
        || capture != grant.evidence.is_some()
        || grant.evidence.as_ref().is_some_and(|evidence| {
            !evidence.allows_offline_capture(config.slot)
                || config.slot.starts_with(&grant.local_repository)
                || grant.local_repository.starts_with(config.slot)
        })
    {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let recovering = tested.status == NodeExecutionStatus::Succeeded;
    let recorded = repository
        .load_candidate_test_receipt(run_id, &test.id)
        .await?;
    if recovering != recorded.is_some()
        || (config.verify_only && !recovering)
        || (describe
            && (tested.status != NodeExecutionStatus::Pending
                || config.profile != OfflineDockerProfile::RustSql))
    {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let prepared = prepare_candidate(&text_grant, &bundle, manifest, vec![]).await?;
    let candidate =
        stage_candidate(staging, run_id, grant, &producer_id, prepared, recovering).await?;

    let slot = OfflineDockerScheduler::open(config.slot).map_err(denied)?;
    let blueprint = grant
        .blueprint_sha256
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let task = OfflineDockerTask {
        grant_id: config.grant_id,
        blueprint_sha256: &blueprint,
        test_node: &test.id,
        profile: config.profile,
    };
    let approved = OfflineDockerGrant::describe(&candidate, task).map_err(denied)?;
    if describe {
        if std::fs::read_dir(config.slot)
            .map_err(|_| HarnessError::ArtifactIntakeDenied)?
            .next()
            .is_some()
        {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        config
            .source_grant
            .as_ref()
            .ok_or(HarnessError::ArtifactIntakeDenied)?
            .verify()?;
        return Ok(IsolatedDockerReconciliation {
            state: OfflineDockerState::AwaitingOperator,
            staging_key: String::new(),
            capture: None,
            tested_candidate: None,
            proposed_grant: Some(approved),
        });
    }
    slot.check_grant(&approved).map_err(denied)?;
    let intake = digest_json(&json!({
        "kind": if review { "docker-review-test-v1" } else { "isolated-docker-test-v1" },
        "grant": approved,
        "slot": config.slot.to_str().ok_or(HarnessError::ArtifactIntakeDenied)?,
        "run_input": run.input_sha256,
        "implementation_output": implementation_output_sha256,
        "resolved_test_request": request_sha256,
    }))?;
    if recovering {
        repository
            .verify_candidate_test_intake(run_id, &test.id, &intake)
            .await?;
    } else {
        repository
            .reserve_candidate_test_intake(run_id, &test.id, &intake)
            .await?;
    }

    let staging_key = candidate
        .git_dir()
        .parent() // published/
        .and_then(Path::parent) // <staging key>/
        .and_then(Path::file_name)
        .and_then(std::ffi::OsStr::to_str)
        .ok_or(HarnessError::ArtifactIntakeDenied)?
        .to_owned();
    let tree = candidate.receipt().tree_sha().to_owned();
    let evidence = grant.evidence.clone();
    let source_grant = config.source_grant.clone();
    let slot_path = config.slot.to_path_buf();
    let grant_id = config.grant_id;
    let profile = config.profile;
    let test_node = test.id.clone();
    let verified_candidate = config.verify_only.then(|| candidate.clone());
    let (state, proof) = tokio::task::spawn_blocking(move || {
        let scan = |png: &[u8]| {
            evidence
                .as_ref()
                .ok_or(DockerHandoffDenied)?
                .scan_offline_screen(png)
                .map_err(|_| DockerHandoffDenied)?;
            source_grant
                .as_ref()
                .ok_or(DockerHandoffDenied)?
                .verify()
                .map_err(denied_grant)
        };
        OfflineDockerScheduler::open(&slot_path)?.reconcile_test(
            &candidate,
            OfflineDockerTask {
                grant_id,
                blueprint_sha256: &blueprint,
                test_node: &test_node,
                profile,
            },
            recovering,
            capture.then_some(&scan),
        )
    })
    .await
    .map_err(|_| HarnessError::ArtifactIntakeDenied)?
    .map_err(denied)?;
    let mut outcome = IsolatedDockerReconciliation {
        state,
        staging_key,
        capture: None,
        tested_candidate: None,
        proposed_grant: None,
    };
    if config.verify_only && (outcome.state != OfflineDockerState::Passed || proof.is_none()) {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    if outcome.state == OfflineDockerState::Failed {
        repository.claim_candidate_test(run_id, &test.id).await?;
        repository
            .fail_node(run_id, &test.id, "isolated Docker test failed")
            .await?;
        return Ok(outcome);
    }
    let Some(proof) = proof else {
        // No SQL claim while the external operator is waiting/running.
        // Recheck the source grant at the dispatch boundary as well as before
        // accepting a result; the slot grant is checked by reconcile_test.
        if let Some(binding) = &config.source_grant {
            binding.verify()?;
        }
        return Ok(outcome);
    };
    let output = json!({"status": "passed"});
    bundle.validate_output(test, &output)?;
    let runtime = parse_digest(
        proof["request"]["profile"]["policySha256"]
            .as_str()
            .ok_or(HarnessError::ArtifactIntakeDenied)?,
    )?;
    let receipt = json!({
        "kind": if review { "docker-review-test-v1" } else { "isolated-docker-test-v1" },
        "intake_sha256": intake,
        "output_sha256": digest_json(&output)?,
        "handoff": proof,
    });
    check_source(&grant.local_repository, &grant.inspected_base).map_err(HandoffError::from)?;
    slot.check_grant(&approved).map_err(denied)?;
    if let Some(binding) = &config.source_grant {
        binding.verify()?;
    }
    if let Some(recorded) = recorded {
        if recorded != receipt
            || tested.output.as_ref() != Some(&output)
            || tested.output_schema_sha256 != Some(schema)
            || tested.runtime_sha256 != Some(runtime)
        {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
    } else {
        repository.claim_candidate_test(run_id, &test.id).await?;
        slot.check_grant(&approved).map_err(denied)?;
        if let Some(binding) = &config.source_grant {
            binding.verify()?;
        }
        repository
            .complete_candidate_test(run_id, &test.id, &output, &schema, &runtime, &receipt)
            .await?;
    }
    if config.verify_only {
        let binding = config
            .source_grant
            .as_ref()
            .ok_or(HarnessError::ArtifactIntakeDenied)?;
        binding.verify()?;
        if review {
            let bytes = slot.read_screenshot().map_err(denied)?;
            slot.check_grant(&approved).map_err(denied)?;
            if receipt["handoff"]["screenshot"]
                != json!({
                    "name": crate::offline_docker::SCREENSHOT_NAME, "mediaType": "image/png",
                    "sizeBytes": bytes.len(), "sha256": format!("{:x}", Sha256::digest(&bytes)),
                })
            {
                return Err(HarnessError::ArtifactIntakeDenied);
            }
            if let Some(candidate) = verified_candidate {
                let test_receipt = CandidateTestReceipt::from_docker_review(
                    candidate.receipt().clone(),
                    test.id.clone(),
                    runtime,
                    digest_json(&receipt)?,
                    Sha256::digest(&bytes).into(),
                );
                outcome.tested_candidate = Some((candidate, test_receipt));
            }
            outcome.capture = Some(VerifiedCapture {
                repository: grant.repository.clone(),
                base: grant.inspected_base.clone(),
                tree,
                output: implementation_output_sha256,
                grant_binding: binding.digest(),
                receipt_digest: digest_json(&receipt)?,
                bytes,
            });
        } else if let Some(candidate) = verified_candidate {
            let test_receipt = CandidateTestReceipt::from_offline_validation(
                candidate.receipt().clone(),
                test.id.clone(),
                runtime,
                digest_json(&receipt)?,
            );
            outcome.tested_candidate = Some((candidate, test_receipt));
        }
    }
    Ok(outcome)
}

fn denied_grant(_: HarnessError) -> DockerHandoffDenied {
    DockerHandoffDenied
}

fn denied(_: crate::offline_docker::DockerHandoffDenied) -> HarnessError {
    HarnessError::ArtifactIntakeDenied
}
