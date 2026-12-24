//! Disposable scheduler test configuration only: not linked into the worker.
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

impl<A, C> Harness<A, C> {
    pub(super) async fn reconcile_isolated_docker_test(
        &self,
        grant: &ArtifactTestGrant,
        staging: Arc<ArtifactStagingStore>,
        config: IsolatedDockerTest<'_>,
    ) -> Result<OfflineDockerState, HarnessError> {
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
        } = self.inspect_artifact_test(run_id, grant).await?;
        let (_, test) = route(&bundle)?.ok_or(HarnessError::ArtifactIntakeDenied)?;
        // Never let an offline result unlock any downstream workflow step.
        if bundle.workflow.spec.nodes.len() != 2 || grant.evidence.is_some() {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        let recovering = tested.status == NodeExecutionStatus::Succeeded;
        let recorded = self
            .repository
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
            self.repository
                .verify_candidate_test_intake(run_id, &test.id, &intake)
                .await?;
        } else {
            self.repository
                .reserve_candidate_test_intake(run_id, &test.id, &intake)
                .await?;
        }

        let (state, proof) = slot
            .reconcile_test(&candidate, task, recovering)
            .map_err(denied)?;
        if state == OfflineDockerState::Failed {
            self.repository
                .claim_candidate_test(run_id, &test.id)
                .await?;
            self.repository
                .fail_node(run_id, &test.id, "isolated Docker test failed")
                .await?;
            return Ok(state);
        }
        let Some(proof) = proof else {
            // No SQL claim while the external operator is waiting/running.
            return Ok(state);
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
            self.repository
                .claim_candidate_test(run_id, &test.id)
                .await?;
            slot.check_grant(&approved).map_err(denied)?;
            self.repository
                .complete_candidate_test(run_id, &test.id, &output, &schema, &runtime, &receipt)
                .await?;
        }
        Ok(state)
    }
}

fn denied(_: crate::offline_docker::DockerHandoffDenied) -> HarnessError {
    HarnessError::ArtifactIntakeDenied
}
