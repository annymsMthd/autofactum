//! One-shot operator reconciliation for an exact, offline-only test node.
use super::*;
use crate::offline_docker::{
    OfflineDockerGrant, OfflineDockerProfile, OfflineDockerScheduler, OfflineDockerState,
    OfflineDockerTask,
};
use uuid::Uuid;

pub(super) struct IsolatedDockerTest<'a> {
    pub slot: &'a Path,
    pub grant_id: Uuid,
    pub profile: OfflineDockerProfile,
}

/// Reconciliation outcome and the verified staging key for operator dispatch.
pub struct IsolatedDockerReconciliation {
    pub state: OfflineDockerState,
    pub staging_key: String,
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
) -> Result<IsolatedDockerReconciliation, HarnessError> {
    let run = repository.load_run(run_id).await?;
    let pinned = repository
        .load_blueprint_version(run.blueprint_version_id)
        .await?;
    if grant_id.is_nil()
        || run.status != RunStatus::Running
        || digest_json(&pinned.definition)? != pinned.content_sha256
    {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let bundle: WorkflowBundle = serde_json::from_value(pinned.definition)?;
    bundle.validate()?;
    let Some((producer, _)) = route(&bundle)? else {
        return Err(HarnessError::ArtifactIntakeDenied);
    };
    if bundle
        .workflow
        .metadata
        .annotations
        .get(ISOLATED_DOCKER_ANNOTATION)
        .map(String::as_str)
        != Some("v1")
        || bundle.workflow.spec.nodes.len() != 2
        || !producer.needs.is_empty()
    {
        return Err(HarnessError::ArtifactIntakeDenied);
    }

    let provision = CandidateProvision::open(root)?;
    let (grant, binding) = provision
        .grant(&repository, &run, &bundle, false)
        .await?
        .ok_or(HarnessError::ArtifactIntakeDenied)?;
    repository
        .verify_candidate_test_intake(run_id, &producer.id, &binding)
        .await?;
    reconcile_isolated_docker_test(
        &repository,
        &grant,
        provision.staging,
        IsolatedDockerTest {
            slot,
            grant_id,
            profile,
        },
    )
    .await
}

pub(super) async fn reconcile_isolated_docker_test(
    repository: &PgRunRepository,
    grant: &ArtifactTestGrant,
    staging: Arc<ArtifactStagingStore>,
    config: IsolatedDockerTest<'_>,
) -> Result<IsolatedDockerReconciliation, HarnessError> {
    let run_id = grant.run_id;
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
    } = inspect_artifact_test(repository, run_id, grant).await?;
    let (_, test) = route(&bundle)?.ok_or(HarnessError::ArtifactIntakeDenied)?;
    // Never let an offline result unlock any downstream workflow step.
    if bundle.workflow.spec.nodes.len() != 2 || grant.evidence.is_some() {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let recovering = tested.status == NodeExecutionStatus::Succeeded;
    let recorded = repository
        .load_candidate_test_receipt(run_id, &test.id)
        .await?;
    if recovering != recorded.is_some() {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let prepared = prepare_candidate(
        run_id,
        grant,
        &producer_id,
        implementation_output_sha256,
        manifest,
    )
    .await?;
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
    slot.check_grant(&approved).map_err(denied)?;
    let intake = digest_json(&json!({
        "kind": "isolated-docker-test-v1",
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

    let (state, proof) = slot
        .reconcile_test(&candidate, task, recovering)
        .map_err(denied)?;
    let staging_key = candidate
        .git_dir()
        .parent() // published/
        .and_then(Path::parent) // <staging key>/
        .and_then(Path::file_name)
        .and_then(std::ffi::OsStr::to_str)
        .ok_or(HarnessError::ArtifactIntakeDenied)?
        .to_owned();
    let outcome = IsolatedDockerReconciliation { state, staging_key };
    if outcome.state == OfflineDockerState::Failed {
        repository.claim_candidate_test(run_id, &test.id).await?;
        repository
            .fail_node(run_id, &test.id, "isolated Docker test failed")
            .await?;
        return Ok(outcome);
    }
    let Some(proof) = proof else {
        // No SQL claim while the external operator is waiting/running.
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
        "kind": "isolated-docker-test-v1",
        "intake_sha256": intake,
        "output_sha256": digest_json(&output)?,
        "handoff": proof,
    });
    check_source(&grant.local_repository, &grant.inspected_base).map_err(HandoffError::from)?;
    slot.check_grant(&approved).map_err(denied)?;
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
        repository
            .complete_candidate_test(run_id, &test.id, &output, &schema, &runtime, &receipt)
            .await?;
    }
    Ok(outcome)
}

fn denied(_: crate::offline_docker::DockerHandoffDenied) -> HarnessError {
    HarnessError::ArtifactIntakeDenied
}
