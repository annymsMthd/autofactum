use super::*;
use crate::artifact_staging::{
    ArtifactPrMetadata, ArtifactPrObservation, ArtifactPrProvider, ArtifactPullRequest,
    EvidenceError, GithubArtifactPrProvider,
};
use autofactum_storage::{CandidateEvidencePublication, NodeExecutionRecord, RunRecord};

const POLICY: &str = "manual";

pub(crate) fn candidate_pr_node<'a>(
    bundle: &'a WorkflowBundle,
    test: &WorkflowNode,
) -> Option<&'a WorkflowNode> {
    // Never treat an ungated, multiple, or indirectly dependent PR as authority.
    let mut publishers = bundle
        .workflow
        .spec
        .nodes
        .iter()
        .filter(|node| node.machine == "github.pull-request");
    let pr = publishers.next()?;
    (publishers.next().is_none()
        && pr.needs.as_slice() == [test.id.as_str()]
        && pr
            .approval
            .as_ref()
            .is_some_and(|gate| gate.policy == POLICY))
    .then_some(pr)
}

impl<A, S, T: GithubTargetPublicationCredential> Harness<A, S, T> {
    pub(crate) async fn advance_artifact_pr(
        &self,
        run: &RunRecord,
        bundle: &WorkflowBundle,
        producer: &WorkflowNode,
        test: &WorkflowNode,
        executions: &[NodeExecutionRecord],
    ) -> Result<bool, HarnessError> {
        let Some(provision) = &self.candidate_provision else {
            return Ok(false);
        };
        let Some(pr) = candidate_pr_node(bundle, test) else {
            return Ok(false);
        };
        let Some(status) = executions
            .iter()
            .find(|node| node.node_id == pr.id)
            .map(|node| node.status)
        else {
            return Ok(false);
        };
        if !matches!(
            status,
            NodeExecutionStatus::Pending | NodeExecutionStatus::Running
        ) {
            return Ok(false);
        }
        let Some((grant, binding)) = provision
            .grant(&self.repository, run, bundle, false)
            .await?
        else {
            return Ok(false);
        };
        self.repository
            .verify_candidate_test_intake(run.id, &producer.id, &binding)
            .await?;
        let docker = grant.docker_review.is_some();
        let offline = provision.isolated_validation(run.id, &grant.local_repository)?;
        if offline.is_some()
            && (bundle.workflow.spec.nodes.len() != 3
                || grant.validation != validation_scope::Capability::RustSqlV1
                || !isolated_docker_workflow(bundle))
        {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        let isolated = offline.is_some();
        let (candidate, test_receipt, prepared, linked) = if docker {
            let (candidate, receipt, prepared) = offline::recover_docker_review(
                &self.repository,
                provision,
                bundle,
                &grant,
                binding,
                RunStatus::Running,
            )
            .await?;
            (candidate, receipt, prepared, None)
        } else if let Some(offline) = &offline {
            let (candidate, receipt, prepared) = offline::recover_isolated_validation(
                &self.repository,
                provision,
                bundle,
                &grant,
                binding,
                offline,
                RunStatus::Running,
            )
            .await?;
            (candidate, receipt, prepared, None)
        } else {
            self.run_or_recover_artifact_test(
                run.id,
                &grant,
                provision.staging.clone(),
                &provision.scratch,
            )
            .await?
        };
        let outputs = executions
            .iter()
            .filter(|entry| entry.status == NodeExecutionStatus::Succeeded)
            .filter_map(|entry| Some((entry.node_id.clone(), entry.output.clone()?)))
            .collect();
        let resolved = bundle.resolve_with(pr, &run.input, &outputs)?;
        if resolved
            .get("repository")
            .is_some_and(|repository| repository.as_str() != Some(grant.repository.as_str()))
        {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        let run_id = run.id;
        let (candidate, action) = plan_candidate_pr(run, pr, candidate, test_receipt).await?;
        let digest = action.approval_digest();
        if status == NodeExecutionStatus::Pending {
            self.repository
                .request_node_approval(run_id, &pr.id, POLICY, &digest)
                .await?;
            return Ok(true);
        }
        let approved = self
            .repository
            .approved_running_node_digest(run_id, &pr.id, POLICY)
            .await?;
        let provider = AuthorizedProvider {
            provider: &self.exact_output,
            runner: &self.runner,
            provision,
            database: &self.repository,
            run,
            bundle,
            producer: &producer.id,
            pr: &pr.id,
            binding,
            prepared: &prepared,
            linked: linked.as_ref(),
        };
        let (result, receipt) = if let Some(evidence) = &grant.evidence {
            let (result, receipt) = evidence
                .store()
                .submit_preflighted(&candidate, &action, &approved, &provider, &prepared)
                .await
                .map_err(|error| match error {
                    EvidenceError::Handoff(error) => HarnessError::Candidate(error),
                    EvidenceError::Validation(error) => HarnessError::ArtifactManifest(error),
                    other => HarnessError::ReviewEvidence(other),
                })?;
            (result, Some(receipt))
        } else {
            (
                candidate
                    .submit_pull_request(&action, &approved, &provider)
                    .await?,
                None,
            )
        };
        let output = json!({"url": result.pull_request_url, "number": result.pull_request_number, "headSha": result.commit_sha});
        bundle.validate_output(pr, &output)?;
        let schema = bundle.output_schema_digest(pr)?;
        if let Some(record_sha256) = receipt {
            if docker || isolated || linked.is_some() {
                provider.verify(&action).await?;
            }
            let publication = CandidateEvidencePublication {
                repository: grant.repository,
                pull_request_number: i64::try_from(result.pull_request_number)
                    .map_err(|_| HarnessError::ArtifactIntakeDenied)?,
                head_sha: result.commit_sha,
                action_sha256: approved,
                record_sha256,
            };
            self.repository
                .complete_candidate_evidence(run_id, &pr.id, &output, &schema, &publication)
                .await?;
        } else {
            self.repository
                .complete_node_with_metadata(run_id, &pr.id, &output, Some(&schema), None)
                .await?;
        }
        Ok(true)
    }
}

pub(super) async fn plan_candidate_pr(
    run: &RunRecord,
    pr: &WorkflowNode,
    candidate: VerifiedCandidate,
    test_receipt: CandidateTestReceipt,
) -> Result<(VerifiedCandidate, ArtifactPullRequest), HarnessError> {
    let issue = run.input["issueNumber"]
        .as_u64()
        .filter(|number| *number > 0)
        .ok_or(HarnessError::InvalidNode)?;
    let run_id = run.id;
    let node_id = pr.id.clone();
    Ok(tokio::task::spawn_blocking(move || {
        let action = candidate.plan_pull_request(
            &test_receipt,
            ArtifactPrMetadata {
                node_id: &node_id,
                base_branch: "main",
                title: &format!("Implement issue #{issue}"),
                commit_message: &format!("Implement issue #{issue}"),
                body: &format!(
                    "Generated by Autofactum run `{}`.\n\nCloses #{issue}",
                    run_id.into_uuid()
                ),
            },
        )?;
        Ok::<_, HandoffError>((candidate, action))
    })
    .await
    .map_err(|_| HarnessError::ArtifactIntakeDenied)??)
}

struct AuthorizedProvider<'a, C> {
    provider: &'a GithubArtifactPrProvider<C>,
    runner: &'a ScriptRunnerClient,
    provision: &'a CandidateProvision,
    database: &'a PgRunRepository,
    run: &'a RunRecord,
    bundle: &'a WorkflowBundle,
    producer: &'a str,
    pr: &'a str,
    binding: [u8; 32],
    prepared: &'a PreparedImplementationArtifact,
    linked: Option<&'a provision::LinkedEvidence>,
}

impl<C: GithubTargetPublicationCredential> AuthorizedProvider<'_, C> {
    async fn verify(&self, action: &ArtifactPullRequest) -> Result<(), HandoffError> {
        Box::pin(self.verify_authority(action, false)).await
    }

    async fn verify_authority(
        &self,
        action: &ArtifactPullRequest,
        before_write: bool,
    ) -> Result<(), HandoffError> {
        let (grant, binding) = self
            .provision
            .grant(self.database, self.run, self.bundle, false)
            .await
            .map_err(|_| HandoffError::ApprovalMismatch)?
            .ok_or(HandoffError::ApprovalMismatch)?;
        if binding != self.binding
            || self
                .database
                .approved_running_node_digest(self.run.id, self.pr, POLICY)
                .await
                .map_err(|_| HandoffError::ApprovalMismatch)?
                != action.approval_digest()
        {
            return Err(HandoffError::ApprovalMismatch);
        }
        if grant.docker_review.is_some() {
            let (_, receipt, _) = offline::recover_docker_review(
                self.database,
                self.provision,
                self.bundle,
                &grant,
                binding,
                RunStatus::Running,
            )
            .await
            .map_err(|_| HandoffError::ApprovalMismatch)?;
            if !action.matches_test_receipt(&receipt) {
                return Err(HandoffError::ApprovalMismatch);
            }
            return Ok(());
        }
        if let Some(offline) = self
            .provision
            .isolated_validation(self.run.id, &grant.local_repository)
            .map_err(|_| HandoffError::ApprovalMismatch)?
        {
            if self.bundle.workflow.spec.nodes.len() != 3
                || grant.validation != validation_scope::Capability::RustSqlV1
                || !isolated_docker_workflow(self.bundle)
            {
                return Err(HandoffError::ApprovalMismatch);
            }
            let (_, receipt, _) = offline::recover_isolated_validation(
                self.database,
                self.provision,
                self.bundle,
                &grant,
                binding,
                &offline,
                RunStatus::Running,
            )
            .await
            .map_err(|_| HandoffError::ApprovalMismatch)?;
            if !action.matches_test_receipt(&receipt) {
                return Err(HandoffError::ApprovalMismatch);
            }
            return Ok(());
        }
        let identity = self
            .runner
            .candidate_identity(&grant.profile)
            .await
            .map_err(|_| HandoffError::ApprovalMismatch)?;
        if &parse_digest(&identity.runtime_sha256).map_err(|_| HandoffError::ApprovalMismatch)?
            != action.runtime_sha256()
        {
            return Err(HandoffError::ApprovalMismatch);
        }
        self.database
            .verify_candidate_test_intake(self.run.id, self.producer, &binding)
            .await
            .map_err(|_| HandoffError::ApprovalMismatch)?;
        if let Some(linked) = self.linked {
            grant
                .evidence
                .as_ref()
                .ok_or(HandoffError::ApprovalMismatch)?
                .verify_link(self.database, linked)
                .await
                .map_err(|_| HandoffError::ApprovalMismatch)?;
        } else if let Some(evidence) = grant.evidence.as_ref().filter(|_| before_write) {
            // Inline evidence is not a linked receipt. Reload the intake and
            // validate its current bytes under the current grant; the initial
            // preflight's prepared value is only the identity to compare to.
            let pinned = inspect_artifact_test(self.database, self.run.id, &grant)
                .await
                .map_err(|_| HandoffError::ApprovalMismatch)?;
            let (images, linked) = evidence
                .load(
                    self.database,
                    self.run.id,
                    self.producer,
                    pinned.implementation_output_sha256,
                )
                .await
                .map_err(|_| HandoffError::ApprovalMismatch)?;
            let fresh = prepare_candidate(&grant, &pinned.bundle, pinned.manifest, images)
                .await
                .map_err(|_| HandoffError::ApprovalMismatch)?;
            if linked.is_some() || fresh.manifest_sha256() != self.prepared.manifest_sha256() {
                return Err(HandoffError::ApprovalMismatch);
            }
        }
        tokio::task::spawn_blocking(move || {
            check_source(&grant.local_repository, &grant.inspected_base)
        })
        .await
        .map_err(|_| HandoffError::ApprovalMismatch)??;
        Ok(())
    }
}

impl<C: GithubTargetPublicationCredential> ArtifactPrProvider for AuthorizedProvider<'_, C> {
    async fn observe(
        &self,
        action: &ArtifactPullRequest,
    ) -> Result<ArtifactPrObservation, HandoffError> {
        self.verify(action).await?;
        let observation = self.provider.observe(action).await?;
        if docker_review_workflow(self.bundle) || self.linked.is_some() {
            self.verify(action).await?;
        }
        Ok(observation)
    }

    async fn submit_once(&self, action: &ArtifactPullRequest) -> Result<(), HandoffError> {
        self.verify(action).await?;
        self.provider
            .submit_once(action, || Box::pin(self.verify_authority(action, true)))
            .await
    }
}
