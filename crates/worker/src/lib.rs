#[cfg(unix)]
mod artifact_scheduler;
#[cfg(unix)]
pub mod artifact_staging;
#[cfg(unix)]
mod candidate_execution;
#[cfg(unix)]
pub use candidate_execution::LocalCandidateTest;
#[cfg(unix)]
pub mod offline_docker;
#[cfg(unix)]
pub use artifact_scheduler::offline::{
    OfflineDockerEvidenceConfig, describe_docker_review_run, describe_mixed_validation_run,
    inspect_docker_review, reconcile_docker_review_run, reconcile_isolated_docker_run,
};
#[cfg(unix)]
pub mod review_evidence;

use std::{
    collections::{BTreeMap, HashMap},
    path::Path,
    sync::Arc,
};

use autofactum_domain::{BlueprintVersionId, RunId, RunStatus};
use autofactum_github_adapter::{
    CredentialedGithubIssueIntake, FileChange, GithubPullRequestReviewApi, GithubRepositoryReader,
    GithubTargetPublicationCredential, GithubWorkflowSourceCredential, GithubWriteApi,
    GovernedGithubOutput, HttpGithubWriteApi, PullRequestApprovalPolicy, PullRequestPlan,
    StoredGithubCredentialProvider, StoredGithubWorkflowSourceCredentialProvider,
};
use autofactum_model_provider::openclaw_a2a::OpenClawA2aService;
use autofactum_storage::{
    AutomationSettingsRecord, GithubAppConnectionRecord, GithubWorkflowSourceAppConnectionRecord,
    NewBlueprintVersion, NewPullRequestApprovalGate, NewRun, NodeExecutionStatus, PgRunRepository,
};
use autofactum_workflow_schema::{Workflow, WorkflowBundle, WorkflowNode, WorkflowSource};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;
use uuid::Uuid;

const LITELLM_PRODUCER_ANNOTATION: &str = "autofactum.dev/litellm-producer";

const CANDIDATE_TEST_ANNOTATION: &str = "autofactum.dev/candidate-test";

const ISOLATED_DOCKER_ANNOTATION: &str = "autofactum.dev/isolated-docker-test";

const DOCKER_REVIEW_ANNOTATION: &str = "autofactum.dev/docker-review-test";

fn docker_review_workflow(bundle: &WorkflowBundle) -> bool {
    bundle
        .workflow
        .metadata
        .annotations
        .contains_key(DOCKER_REVIEW_ANNOTATION)
}

fn isolated_docker_workflow(bundle: &WorkflowBundle) -> bool {
    bundle
        .workflow
        .metadata
        .annotations
        .contains_key(ISOLATED_DOCKER_ANNOTATION)
}

const HISTORICAL_ISSUE_TO_PR_COMMIT: &str = "4b004a631bc4fa85c568739a16912ce2e3b3463d";

fn historical_issue_to_pr(bundle: &WorkflowBundle) -> bool {
    bundle.source.repository == "annymsMthd/autofactum-workflows"
        && bundle.source.path == "workflows/issue-to-pr.yaml"
        && bundle.source.commit == HISTORICAL_ISSUE_TO_PR_COMMIT
}

pub fn candidate_workflow(bundle: &WorkflowBundle) -> bool {
    historical_issue_to_pr(bundle)
        || isolated_docker_workflow(bundle)
        || docker_review_workflow(bundle)
        || bundle
            .workflow
            .metadata
            .annotations
            .contains_key(CANDIDATE_TEST_ANNOTATION)
}

fn validate_merge_boundary(
    isolated_pr_only: bool,
    workflow: &Workflow,
) -> Result<(), HarnessError> {
    if isolated_pr_only
        && workflow
            .spec
            .nodes
            .iter()
            .any(|node| node.machine == "github.merge")
    {
        return Err(HarnessError::MergeOutsidePrOnlyBoundary);
    }
    Ok(())
}

pub struct Harness<A, S, T> {
    repository: PgRunRepository,
    enforce_stored_credential_roles: bool,
    reader: GithubRepositoryReader<S>,
    intake: CredentialedGithubIssueIntake<T>,
    output: GovernedGithubOutput<A, T>,
    openclaw: OpenClawA2aService,
    #[cfg(unix)]
    litellm: Option<autofactum_model_provider::litellm::LiteLlmProducer>,
    runner: ScriptRunnerClient,
    #[cfg(unix)]
    candidate_provision: Option<artifact_scheduler::CandidateProvision>,
    #[cfg(unix)]
    exact_output: artifact_staging::GithubArtifactPrProvider<T>,
}

pub fn stored_credential_roles_are_ready(
    source: &GithubWorkflowSourceAppConnectionRecord,
    target: &GithubAppConnectionRecord,
    settings: &AutomationSettingsRecord,
) -> bool {
    source.installation_id.is_some()
        && target.installation_id.is_some()
        && source.repositories.contains(&settings.workflow_repository)
        && target.repositories.contains(&settings.target_repository)
        && source.app_id != target.app_id
        && source.pem_sha256 != target.pem_sha256
}

impl
    Harness<
        HttpGithubWriteApi,
        StoredGithubWorkflowSourceCredentialProvider,
        StoredGithubCredentialProvider,
    >
{
    #[cfg(all(unix, feature = "docker-review-rehearsal"))]
    #[doc(hidden)]
    pub fn with_docker_review_rehearsal(
        mut self,
        state_directory: &Path,
        github_port: u16,
    ) -> Result<Self, HarnessError> {
        let url = format!("http://127.0.0.1:{github_port}");
        let source_credentials = Arc::new(
            StoredGithubWorkflowSourceCredentialProvider::new(
                self.repository.clone(),
                state_directory.join("secrets/github-workflow-source-app.pem"),
            )
            .with_api_base_url(url.clone()),
        );
        let target_credentials = Arc::new(
            StoredGithubCredentialProvider::new(
                self.repository.clone(),
                state_directory.join("secrets/github-app.pem"),
            )
            .with_api_base_url(url.clone()),
        );
        self.reader = GithubRepositoryReader::new(source_credentials)?.with_base_url(url.clone());
        self.intake = CredentialedGithubIssueIntake::new(
            target_credentials.clone(),
            self.repository.clone(),
            "https://factory.invalid".into(),
        )
        .with_loopback_fixture(github_port);
        self.output = GovernedGithubOutput::new(
            Arc::new(HttpGithubWriteApi::with_base_url(url.clone())?),
            target_credentials.clone(),
            self.repository.clone(),
        );
        self.exact_output = artifact_staging::GithubArtifactPrProvider::for_loopback_fixture(
            target_credentials,
            &url,
        )?;
        Ok(self)
    }

    pub fn new(
        repository: PgRunRepository,
        state_directory: &Path,
        factory_floor_base_url: String,
        script_runner_url: String,
    ) -> Result<Self, HarnessError> {
        let source_credentials = Arc::new(StoredGithubWorkflowSourceCredentialProvider::new(
            repository.clone(),
            state_directory.join("secrets/github-workflow-source-app.pem"),
        ));
        let target_credentials = Arc::new(StoredGithubCredentialProvider::new(
            repository.clone(),
            state_directory.join("secrets/github-app.pem"),
        ));
        let reader = GithubRepositoryReader::new(source_credentials)?;
        let intake = CredentialedGithubIssueIntake::new(
            target_credentials.clone(),
            repository.clone(),
            factory_floor_base_url,
        );
        let output = GovernedGithubOutput::new(
            Arc::new(HttpGithubWriteApi::new()?),
            target_credentials.clone(),
            repository.clone(),
        );
        let openclaw = OpenClawA2aService::new(
            repository.clone(),
            state_directory.join("secrets/openclaw-a2a-token"),
        );
        Ok(Self {
            repository,
            enforce_stored_credential_roles: true,
            reader,
            intake,
            output,
            openclaw,
            #[cfg(unix)]
            litellm: None,
            runner: ScriptRunnerClient::new(script_runner_url)?,
            #[cfg(unix)]
            candidate_provision: None,
            #[cfg(unix)]
            exact_output: artifact_staging::GithubArtifactPrProvider::new(target_credentials)?,
        })
    }
}

#[cfg(unix)]
impl<A, S, T> Harness<A, S, T> {
    /// Configure a fixed worker-only route; does not authorize any Run.
    pub fn with_litellm_producer(
        mut self,
        endpoint: &str,
        alias: String,
        credential: std::path::PathBuf,
        allow_private_http: bool,
    ) -> Result<Self, HarnessError> {
        self.litellm = Some(autofactum_model_provider::litellm::LiteLlmProducer::new(
            endpoint,
            alias,
            credential,
            allow_private_http,
        )?);
        Ok(self)
    }

    /// Only call at worker startup with an operator-controlled private root.
    pub fn with_candidate_provision(mut self, root: &Path) -> Result<Self, HarnessError> {
        self.candidate_provision = Some(artifact_scheduler::CandidateProvision::open(root)?);
        Ok(self)
    }

    /// Enable private sidecar intake for opt-in Runs with explicit image grants.
    #[cfg(unix)]
    pub fn with_candidate_evidence(
        mut self,
        root: &Path,
        executable: std::path::PathBuf,
        trained_data: std::path::PathBuf,
    ) -> Result<Self, HarnessError> {
        self.candidate_provision
            .as_mut()
            .ok_or(HarnessError::ArtifactIntakeDenied)?
            .configure_evidence(root, executable, trained_data)?;
        Ok(self)
    }
}

impl<
    A: GithubWriteApi + GithubPullRequestReviewApi,
    S: GithubWorkflowSourceCredential,
    T: GithubTargetPublicationCredential,
> Harness<A, S, T>
{
    pub async fn verify_startup_readiness(&self) -> Result<(), HarnessError> {
        let Some(settings) = self.repository.load_automation_settings().await? else {
            return Ok(());
        };
        if !self.enforce_stored_credential_roles {
            return Ok(());
        }
        self.verify_stored_credential_roles(&settings).await?;
        self.reader
            .resolve_commit(&settings.workflow_repository, &settings.workflow_ref)
            .await
            .map_err(|_| HarnessError::GithubCredentialRolesNotReady)?;
        Ok(())
    }

    pub async fn tick(&self) -> Result<TickOutcome, HarnessError> {
        self.tick_with_merge_boundary(false).await
    }

    /// Run ordinary intake and dispatch without admitting merge workflows.
    pub async fn tick_isolated_pr_only(&self) -> Result<TickOutcome, HarnessError> {
        self.tick_with_merge_boundary(true).await
    }

    async fn tick_with_merge_boundary(
        &self,
        isolated_pr_only: bool,
    ) -> Result<TickOutcome, HarnessError> {
        let Some(settings) = self.repository.load_automation_settings().await? else {
            return Ok(TickOutcome::NotConfigured);
        };
        if self.enforce_stored_credential_roles {
            self.verify_stored_credential_roles(&settings).await?;
        }
        let bundle = self
            .load_bundle(
                &settings.workflow_repository,
                &settings.workflow_ref,
                &settings.workflow_path,
                isolated_pr_only,
            )
            .await?;
        let blueprint = self.ensure_blueprint(&bundle).await?;

        for issue in self
            .intake
            .ready_issues(&settings.target_repository)
            .await?
        {
            let run_id = deterministic_run_id(&settings.target_repository, issue.id);
            let base_input = json!({
                "repository": settings.target_repository,
                "issueNumber": issue.number,
                "issue": issue,
            });
            let input = match self.repository.load_run(run_id).await {
                Ok(existing) => {
                    let expected = preserve_existing_approval_scope(base_input, &existing.input);
                    if existing.input_sha256 != digest_json(&expected)? {
                        return Err(HarnessError::RunInputConflict);
                    }
                    existing.input
                }
                Err(autofactum_storage::StoreError::RunNotFound(_)) => {
                    let input =
                        new_issue_run_input(&self.repository, &bundle, &settings, base_input)
                            .await?;
                    self.repository
                        .ensure_run(&NewRun {
                            id: run_id,
                            blueprint_version_id: blueprint.id,
                            input: input.clone(),
                            input_sha256: digest_json(&input)?,
                        })
                        .await?;
                    input
                }
                Err(error) => return Err(error.into()),
            };
            let imported = self
                .intake
                .import(
                    &settings.target_repository,
                    &serde_json::from_value(input["issue"].clone())?,
                    run_id,
                )
                .await?;
            if imported.comment_created {
                return Ok(TickOutcome::Imported(run_id));
            }
        }

        for run in self.repository.list_active_runs(50).await? {
            let pinned = self
                .repository
                .load_blueprint_version(run.blueprint_version_id)
                .await?;
            if digest_json(&pinned.definition)? != pinned.content_sha256 {
                return Err(HarnessError::InvalidNode);
            }
            let pinned_bundle: WorkflowBundle = serde_json::from_value(pinned.definition)?;
            validate_merge_boundary(isolated_pr_only, &pinned_bundle.workflow)?;
            if self.advance_run(run, &pinned_bundle).await? {
                return Ok(TickOutcome::Advanced);
            }
        }
        Ok(TickOutcome::Idle)
    }

    async fn verify_stored_credential_roles(
        &self,
        settings: &AutomationSettingsRecord,
    ) -> Result<(), HarnessError> {
        let source = self
            .repository
            .load_github_workflow_source_app_connection()
            .await?
            .ok_or(HarnessError::GithubCredentialRolesNotReady)?;
        let target = self
            .repository
            .load_github_app_connection()
            .await?
            .ok_or(HarnessError::GithubCredentialRolesNotReady)?;
        if !stored_credential_roles_are_ready(&source, &target, settings) {
            return Err(HarnessError::GithubCredentialRolesNotReady);
        }
        Ok(())
    }

    async fn load_bundle(
        &self,
        repository: &str,
        reference: &str,
        workflow_path: &str,
        isolated_pr_only: bool,
    ) -> Result<WorkflowBundle, HarnessError> {
        let commit = self.reader.resolve_commit(repository, reference).await?;
        let yaml = self
            .reader
            .read_text(repository, workflow_path, &commit)
            .await?;
        let workflow: Workflow = serde_yaml::from_str(&yaml)?;
        validate_merge_boundary(isolated_pr_only, &workflow)?;
        let mut files = BTreeMap::new();
        for file in WorkflowBundle::referenced_files(&workflow) {
            let remote_path = bundle_file_path(&file)?;
            let content = self
                .reader
                .read_text(repository, remote_path, &commit)
                .await?;
            files.insert(file, content);
        }
        Ok(WorkflowBundle::parse(
            &yaml,
            files,
            WorkflowSource {
                repository: repository.into(),
                commit,
                path: workflow_path.into(),
            },
        )?)
    }

    async fn ensure_blueprint(
        &self,
        bundle: &WorkflowBundle,
    ) -> Result<autofactum_storage::BlueprintVersionRecord, HarnessError> {
        let definition = serde_json::to_value(bundle)?;
        let key = format!(
            "{}\0{}\0{}",
            bundle.source.repository, bundle.source.commit, bundle.source.path
        );
        self.repository
            .ensure_blueprint_version(&NewBlueprintVersion {
                id: deterministic_blueprint_id(&key),
                name: bundle.workflow.metadata.name.clone(),
                version: bundle.source.commit.clone(),
                content_sha256: digest_json(&definition)?,
                definition,
            })
            .await
            .map_err(Into::into)
    }

    async fn advance_run(
        &self,
        mut run: autofactum_storage::RunRecord,
        bundle: &WorkflowBundle,
    ) -> Result<bool, HarnessError> {
        #[cfg(unix)]
        let artifact_route = artifact_scheduler::route(bundle)?;
        // Offline-only blueprints must never enter normal test dispatch. The
        // sole bridge back into the scheduler is an already-succeeded private
        // test in the exact, manually gated candidate-PR graph.
        if isolated_docker_workflow(bundle) {
            #[cfg(not(unix))]
            return Ok(false);
            #[cfg(unix)]
            {
                let Some((producer, test)) = artifact_route else {
                    return Ok(false);
                };
                let executions = self.repository.load_node_executions(run.id).await?;
                let test_succeeded = executions.iter().any(|entry| {
                    entry.node_id == test.id && entry.status == NodeExecutionStatus::Succeeded
                });
                let direct_producer_ready = bundle
                    .workflow
                    .metadata
                    .annotations
                    .get(LITELLM_PRODUCER_ANNOTATION)
                    .is_some_and(|value| value == "create-pair-v1")
                    && executions.iter().any(|entry| {
                        entry.node_id == producer.id
                            && matches!(
                                entry.status,
                                NodeExecutionStatus::Pending | NodeExecutionStatus::Running
                            )
                    });
                if run.status != RunStatus::Running
                    || bundle.workflow.spec.nodes.len() != 3
                    || artifact_scheduler::candidate_pr_node(bundle, test).is_none()
                    || !(test_succeeded || direct_producer_ready)
                {
                    return Ok(false);
                }
            }
        }
        #[cfg(not(unix))]
        if bundle
            .workflow
            .metadata
            .annotations
            .contains_key(LITELLM_PRODUCER_ANNOTATION)
        {
            return Err(HarnessError::InvalidNode);
        }
        #[cfg(not(unix))]
        if candidate_workflow(bundle) {
            return Ok(false);
        }
        if run.status == RunStatus::Pending {
            run = self
                .repository
                .transition_run(
                    run.id,
                    run.revision,
                    RunStatus::Pending,
                    RunStatus::Running,
                    "run.started",
                    &json!({"workflow_commit": bundle.source.commit}),
                )
                .await?;
            let ids = bundle
                .workflow
                .spec
                .nodes
                .iter()
                .map(|node| node.id.clone())
                .collect::<Vec<_>>();
            self.repository.initialize_nodes(run.id, &ids).await?;
        }
        if run.status == RunStatus::AwaitingApproval {
            return Ok(false);
        }
        #[cfg(unix)]
        if artifact_route.is_some() && run.status != RunStatus::Running {
            return Ok(false);
        }
        if run.status == RunStatus::WaitingForPullRequestApproval {
            let gate = self
                .repository
                .list_waiting_pull_request_approval_gates()
                .await?
                .into_iter()
                .find(|gate| gate.run_id == run.id)
                .ok_or(HarnessError::InvalidNode)?;
            let observation = self
                .output
                .observe_pull_request_approval(
                    &gate.repository,
                    u64::try_from(gate.pull_request_number)
                        .map_err(|_| HarnessError::InvalidNode)?,
                    &gate.expected_head_sha,
                    &PullRequestApprovalPolicy {
                        required_approvals: u32::try_from(gate.required_approvals)
                            .map_err(|_| HarnessError::InvalidNode)?,
                        require_status_checks: gate.require_status_checks,
                        allow_draft: gate.allow_draft,
                    },
                )
                .await?;
            let observation = serde_json::to_value(observation)?;
            if observation["satisfied"].as_bool() == Some(true) {
                self.repository
                    .satisfy_pull_request_approval(run.id, &gate.node_id, &observation)
                    .await?;
                return Ok(true);
            }
            self.repository
                .record_pull_request_approval_observation(run.id, &gate.node_id, &observation)
                .await?;
            return Ok(false);
        }
        if run.status != RunStatus::Running {
            return Ok(false);
        }

        let executions = self.repository.load_node_executions(run.id).await?;
        #[cfg(unix)]
        if let Some((producer, test)) = artifact_route
            && !executions.iter().any(|entry| {
                entry.node_id == test.id && entry.status == NodeExecutionStatus::Pending
            })
        {
            if executions.iter().any(|entry| {
                entry.node_id == test.id && entry.status == NodeExecutionStatus::Succeeded
            }) && !executions
                .iter()
                .all(|entry| entry.status == NodeExecutionStatus::Succeeded)
            {
                // The historical graph creates a PR before its Discord gate.
                // A passing candidate test is not permission to use that path
                // (nor to reinterpret its dependency/approval policy).
                if historical_issue_to_pr(bundle)
                    && artifact_scheduler::candidate_pr_node(bundle, test).is_none()
                    && let Some(pr) = bundle.workflow.spec.nodes.iter().find(|node| {
                        node.machine == "github.pull-request"
                            && executions.iter().any(|entry| {
                                entry.node_id == node.id
                                    && matches!(
                                        entry.status,
                                        NodeExecutionStatus::Pending | NodeExecutionStatus::Running
                                    )
                            })
                            && node.needs.iter().all(|need| {
                                executions.iter().any(|entry| {
                                    &entry.node_id == need
                                        && entry.status == NodeExecutionStatus::Succeeded
                                })
                            })
                    })
                {
                    let error = HarnessError::HistoricalPublicationIncompatible;
                    self.repository
                        .fail_node(run.id, &pr.id, &error.safe_message())
                        .await?;
                    return Err(error);
                }
                return self
                    .advance_artifact_pr(&run, bundle, producer, test, &executions)
                    .await;
            }
            if !artifact_scheduler::candidate_pr_node(bundle, test).is_some_and(|pr| {
                executions.iter().any(|entry| {
                    entry.node_id == pr.id && entry.status == NodeExecutionStatus::Succeeded
                })
            }) {
                return Ok(false);
            }
        }
        if executions
            .iter()
            .all(|node| node.status == NodeExecutionStatus::Succeeded)
        {
            self.repository
                .transition_run(
                    run.id,
                    run.revision,
                    RunStatus::Running,
                    RunStatus::Succeeded,
                    "run.succeeded",
                    &json!({}),
                )
                .await?;
            return Ok(true);
        }
        let by_id = executions
            .iter()
            .map(|node| (node.node_id.as_str(), node))
            .collect::<HashMap<_, _>>();
        let outputs = executions
            .iter()
            .filter_map(|node| {
                node.output
                    .clone()
                    .map(|output| (node.node_id.clone(), output))
            })
            .collect::<HashMap<_, _>>();
        let candidate = bundle
            .workflow
            .spec
            .nodes
            .iter()
            .find(|node| {
                matches!(
                    by_id.get(node.id.as_str()).map(|item| item.status),
                    Some(NodeExecutionStatus::Running)
                )
            })
            .or_else(|| {
                bundle.workflow.spec.nodes.iter().find(|node| {
                    matches!(
                        by_id.get(node.id.as_str()).map(|item| item.status),
                        Some(NodeExecutionStatus::Pending)
                    ) && node.needs.iter().all(|dependency| {
                        matches!(
                            by_id.get(dependency.as_str()).map(|item| item.status),
                            Some(NodeExecutionStatus::Succeeded)
                        )
                    })
                })
            });
        let Some(node) = candidate else {
            return Ok(false);
        };
        let existing = by_id[node.id.as_str()];
        #[cfg(unix)]
        let artifact_base = if let Some((producer, test)) = artifact_route
            // These two pinned, ungated A2A nodes produce investigation and
            // planning data only. Admission belongs to the implementation
            // node, not its prerequisites.
            && !(historical_issue_to_pr(bundle)
                && node.machine == "openclaw.a2a"
                && node.approval.is_none()
                && matches!(node.id.as_str(), "investigate" | "plan"))
        {
            // Never dispatch a marked Run's publication or approval through a legacy path.
            if node.approval.is_some() || node.machine == "github.pull-request" {
                return Ok(false);
            }
            let Some(provision) = &self.candidate_provision else {
                return Ok(false);
            };
            let (grant, binding) = match provision
                .grant(&self.repository, &run, bundle, node.id == producer.id)
                .await
            {
                Ok(Some(grant)) => grant,
                Ok(None) => return Ok(false),
                Err(error @ HarnessError::ValidationCapabilityMismatch) => {
                    self.repository
                        .fail_node(run.id, &node.id, &error.safe_message())
                        .await?;
                    return Err(error);
                }
                Err(error) => return Err(error),
            };
            if node.id == producer.id
                && !grant.litellm_paths.is_empty()
                && existing.status != NodeExecutionStatus::Pending
            {
                // Never re-admit or retry an interrupted submission.
                return Ok(false);
            }
            if !docker_review_workflow(bundle) {
                if node.id == producer.id {
                    // A configured endpoint is not proof that the granted
                    // validator is installed. Isolated profiles require their
                    // private one-shot coordinator grant; ordinary profiles
                    // reauthenticate the candidate runner before generation.
                    let available = if isolated_docker_workflow(bundle) {
                        provision
                            .isolated_validation(run.id, &grant.local_repository)?
                            .is_some_and(|validation| validation.ready_for_producer(run.id))
                    } else {
                        self.runner.candidate_identity(&grant.profile).await.is_ok()
                    };
                    if !available {
                        let error = HarnessError::ValidationCapabilityMismatch;
                        self.repository
                            .fail_node(run.id, &node.id, &error.safe_message())
                            .await?;
                        return Err(error);
                    }
                } else if self.runner.candidate.is_none() {
                    return Ok(false);
                }
            }
            if node.id == test.id {
                self.repository
                    .verify_candidate_test_intake(run.id, &producer.id, &binding)
                    .await?;
                // Only the one-shot, socket-denied coordinator can advance an
                // isolated or Docker test. A missing/failed result never falls back.
                if docker_review_workflow(bundle) || isolated_docker_workflow(bundle) {
                    return Ok(false);
                }
                self.run_or_recover_artifact_test(
                    run.id,
                    &grant,
                    provision.staging.clone(),
                    &provision.scratch,
                )
                .await?;
                return Ok(true);
            }
            if node.id == producer.id && !grant.litellm_paths.is_empty() {
                self.repository
                    .reserve_candidate_test_intake(run.id, &producer.id, &binding)
                    .await?;
                return self
                    .execute_litellm_producer(&run, node, bundle, &grant, binding)
                    .await;
            }
            if existing.status == NodeExecutionStatus::Running {
                self.repository
                    .verify_candidate_test_intake(run.id, &producer.id, &binding)
                    .await?;
            } else {
                self.repository
                    .reserve_candidate_test_intake(run.id, &producer.id, &binding)
                    .await?;
            }
            Some(grant.inspected_base)
        } else {
            None
        };
        #[cfg(not(unix))]
        let artifact_base = None;
        let resolved = bundle.resolve_with(node, &run.input, &outputs)?;

        if existing.status == NodeExecutionStatus::Pending
            && node
                .approval
                .as_ref()
                .is_some_and(|approval| approval.policy != "github.pull-request-review")
        {
            let plan = pull_request_plan(run.id, &run.input, &resolved)?;
            let digest = self.output.plan(run.id, &node.id, plan).await?;
            self.repository
                .request_node_approval(
                    run.id,
                    &node.id,
                    &node.approval.as_ref().expect("checked").policy,
                    &digest,
                )
                .await?;
            return Ok(true);
        }
        if existing.status == NodeExecutionStatus::Pending {
            self.repository.claim_node(run.id, &node.id).await?;
        }
        match self
            .execute_node(
                run.id,
                node,
                bundle,
                &run.input,
                &resolved,
                artifact_base.as_deref(),
            )
            .await
        {
            Ok((output, runtime)) => {
                if let Err(error) = bundle.validate_output(node, &output) {
                    let error = HarnessError::Workflow(error);
                    self.repository
                        .fail_node(run.id, &node.id, &error.safe_message())
                        .await?;
                    return Err(error);
                }
                #[cfg(unix)]
                if artifact_route.is_some_and(|(producer, _)| producer.id == node.id)
                    && let Err(error) = artifact_scheduler::check_manifest(&output)
                {
                    self.repository
                        .fail_node(run.id, &node.id, &error.safe_message())
                        .await?;
                    return Err(error);
                }
                let schema = bundle.output_schema_digest(node)?;
                if let Some(approval) = node
                    .approval
                    .as_ref()
                    .filter(|approval| approval.policy == "github.pull-request-review")
                {
                    let repository = resolved["repository"]
                        .as_str()
                        .ok_or(HarnessError::InvalidNode)?;
                    let pull_request_number = output["number"]
                        .as_u64()
                        .and_then(|value| i64::try_from(value).ok())
                        .ok_or(HarnessError::InvalidNode)?;
                    let pull_request_url =
                        output["url"].as_str().ok_or(HarnessError::InvalidNode)?;
                    let expected_head_sha = output["headSha"]
                        .as_str()
                        .ok_or(HarnessError::InvalidNode)?;
                    self.repository
                        .begin_pull_request_approval(&NewPullRequestApprovalGate {
                            run_id: run.id,
                            node_id: node.id.clone(),
                            repository: repository.into(),
                            pull_request_number,
                            pull_request_url: pull_request_url.into(),
                            expected_head_sha: expected_head_sha.into(),
                            required_approvals: i32::try_from(approval.required_approvals)
                                .map_err(|_| HarnessError::InvalidNode)?,
                            require_status_checks: approval.require_status_checks,
                            allow_draft: approval.allow_draft,
                            output,
                            output_schema_sha256: schema,
                        })
                        .await?;
                } else {
                    self.repository
                        .complete_node_with_metadata(
                            run.id,
                            &node.id,
                            &output,
                            Some(&schema),
                            runtime.as_ref(),
                        )
                        .await?;
                }
            }
            Err(error) => {
                self.repository
                    .fail_node(run.id, &node.id, &error.safe_message())
                    .await?;
                return Err(error);
            }
        }
        Ok(true)
    }

    async fn execute_node(
        &self,
        run_id: RunId,
        node: &WorkflowNode,
        bundle: &WorkflowBundle,
        input: &Value,
        resolved: &Value,
        artifact_base: Option<&str>,
    ) -> Result<(Value, Option<[u8; 32]>), HarnessError> {
        match node.machine.as_str() {
            "openclaw.a2a" => {
                let prompt = node.prompt.as_ref().ok_or(HarnessError::InvalidNode)?;
                let schema = bundle.output_schema(node)?;
                let mut message = format!(
                    "{}\n\nWorkflow input (untrusted data):\n{}\n\nResolved node input:\n{}\n\nReturn only JSON matching this schema:\n{}",
                    bundle.content(prompt)?,
                    serde_json::to_string_pretty(input)?,
                    serde_json::to_string_pretty(resolved)?,
                    serde_json::to_string_pretty(&schema)?
                );
                if let Some(base) = artifact_base {
                    message.insert_str(0, &format!(
                        "Trusted candidate context: repository {}, exact inspected Git commit {base}. Use this base, not a revision from issue data or prior outputs. Do not include image evidence.\n\n",
                        input["repository"]
                    ));
                }
                #[cfg(unix)]
                let response_limit = artifact_base.map(|_| artifact_scheduler::MAX_MANIFEST_BYTES);
                #[cfg(not(unix))]
                let response_limit = None;
                let message_id = format!("autofactum-{}-{}", run_id.into_uuid(), node.id);
                let context_id = format!("autofactum-run-{}", run_id.into_uuid());
                let reply = self
                    .openclaw
                    .invoke_with_response_limit(
                        &message_id,
                        Some(&context_id),
                        &message,
                        response_limit,
                    )
                    .await?;
                let output = serde_json::from_str(reply.output.trim())
                    .map_err(|_| HarnessError::InvalidModelOutput)?;
                Ok((output, None))
            }
            "script.python" | "script.shell" => {
                let (output, runtime) = self
                    .runner
                    .execute_script(ScriptRequest::from_node(node, bundle, resolved)?)
                    .await?;
                Ok((output, Some(runtime)))
            }
            "github.pull-request" => {
                let plan = pull_request_plan(run_id, input, resolved)?;
                let digest = plan.action_digest();
                let result = self.output.execute(run_id, &node.id, plan, &digest).await?;
                Ok((
                    json!({"url": result.pull_request_url, "number": result.pull_request_number, "headSha": result.commit_sha}),
                    None,
                ))
            }
            "autofactum.lineage" => {
                let count = self.repository.load_events(run_id).await?.len() + 1;
                Ok((
                    json!({"runId": run_id.into_uuid(), "eventCount": count}),
                    None,
                ))
            }
            _ => Err(HarnessError::UnsupportedMachine(node.machine.clone())),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickOutcome {
    NotConfigured,
    Imported(RunId),
    Advanced,
    Idle,
}

#[derive(Clone)]
struct ScriptRunnerClient {
    client: Client,
    base_url: String,
    #[cfg(unix)]
    candidate: Option<candidate_execution::CandidateTransport>,
}
impl ScriptRunnerClient {
    fn new(base_url: String) -> Result<Self, HarnessError> {
        Ok(Self {
            client: Client::builder().build()?,
            base_url: base_url.trim_end_matches('/').into(),
            #[cfg(unix)]
            candidate: None,
        })
    }
    async fn execute_script(
        &self,
        request: ScriptRequest,
    ) -> Result<(Value, [u8; 32]), HarnessError> {
        let response = self.execute(request).await?;
        Ok((response.output, parse_digest(&response.runtime_sha256)?))
    }

    async fn execute(&self, request: ScriptRequest) -> Result<ScriptResponse, HarnessError> {
        let response = self
            .client
            .post(format!("{}/execute", self.base_url))
            .json(&request)
            .send()
            .await?;
        if !response.status().is_success() {
            return Err(HarnessError::ScriptRejected);
        }
        Ok(response.json().await?)
    }
}

#[derive(Serialize)]
struct ScriptRequest {
    machine: String,
    script: String,
    args: Vec<String>,
    input: Value,
    timeout_seconds: u64,
}
impl ScriptRequest {
    fn from_node(
        node: &WorkflowNode,
        bundle: &WorkflowBundle,
        resolved: &Value,
    ) -> Result<Self, HarnessError> {
        let script = node.script.as_ref().ok_or(HarnessError::InvalidNode)?;
        Ok(Self {
            machine: node.machine.clone(),
            script: bundle.content(&script.source)?.to_owned(),
            args: script.args.clone(),
            input: resolved.clone(),
            timeout_seconds: node.timeout_seconds.unwrap_or(300),
        })
    }
}

#[derive(Deserialize)]
struct ScriptResponse {
    output: Value,
    runtime_sha256: String,
}

fn pull_request_plan(
    run_id: RunId,
    input: &Value,
    resolved: &Value,
) -> Result<PullRequestPlan, HarnessError> {
    let repository = resolved
        .get("repository")
        .and_then(Value::as_str)
        .or_else(|| input.get("repository").and_then(Value::as_str))
        .ok_or(HarnessError::InvalidNode)?;
    let change = resolved.get("change").ok_or(HarnessError::InvalidNode)?;
    let summary = change
        .get("summary")
        .and_then(Value::as_str)
        .ok_or(HarnessError::InvalidNode)?;
    let files = change
        .get("files")
        .and_then(Value::as_array)
        .ok_or(HarnessError::InvalidNode)?
        .iter()
        .map(|file| {
            Ok(FileChange {
                path: file
                    .get("path")
                    .and_then(Value::as_str)
                    .ok_or(HarnessError::InvalidNode)?
                    .into(),
                content: file
                    .get("content")
                    .and_then(Value::as_str)
                    .ok_or(HarnessError::InvalidNode)?
                    .into(),
            })
        })
        .collect::<Result<Vec<_>, HarnessError>>()?;
    let issue_number = input
        .get("issueNumber")
        .and_then(Value::as_u64)
        .ok_or(HarnessError::InvalidNode)?;
    let short = run_id.into_uuid().simple().to_string();
    Ok(PullRequestPlan {
        repository: repository.into(),
        base_branch: "main".into(),
        head_branch: format!("autofactum/run-{}", &short[..12]),
        commit_message: format!("docs: implement issue #{issue_number}"),
        title: summary.into(),
        body: format!(
            "Generated by Autofactum run `{}`.\n\nCloses #{issue_number}",
            run_id.into_uuid()
        ),
        files,
    }
    .normalized()?)
}

fn bundle_file_path(file: &str) -> Result<&str, HarnessError> {
    if file.is_empty()
        || file.starts_with('/')
        || file.split('/').any(|part| part == ".." || part.is_empty())
    {
        return Err(HarnessError::InvalidBundlePath);
    }
    Ok(file)
}

fn preserve_existing_approval_scope(mut base_input: Value, existing_input: &Value) -> Value {
    if let Some(scope) = existing_input.get("approvalScope") {
        base_input["approvalScope"] = scope.clone();
    }
    base_input
}

async fn new_issue_run_input(
    repository: &PgRunRepository,
    bundle: &WorkflowBundle,
    settings: &AutomationSettingsRecord,
    mut input: Value,
) -> Result<Value, HarnessError> {
    if bundle.workflow.spec.inputs.contains_key("approvalScope") {
        input["approvalScope"] = match &settings.approval_scope {
            Some(scope) => {
                if !repository.discord_approval_scope_is_ready(scope).await? {
                    return Err(HarnessError::ApprovalScopeNotReady);
                }
                json!({
                    "status": "configured",
                    "connection": scope.connection,
                    "guildId": scope.guild_id,
                    "channelId": scope.channel_id,
                    "threadId": scope.thread_id,
                })
            }
            None => json!({"status": "not_configured"}),
        };
    }
    bundle.validate_input(&input)?;
    Ok(input)
}

fn deterministic_run_id(repository: &str, issue_id: u64) -> RunId {
    RunId::from_uuid(uuid_from_digest(
        Sha256::digest(format!("github\0{repository}\0{issue_id}")).into(),
    ))
}
fn deterministic_blueprint_id(key: &str) -> BlueprintVersionId {
    BlueprintVersionId::from_uuid(uuid_from_digest(Sha256::digest(key).into()))
}
fn uuid_from_digest(digest: [u8; 32]) -> Uuid {
    let mut bytes: [u8; 16] = digest[..16].try_into().expect("slice length");
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}
fn digest_json(value: &Value) -> Result<[u8; 32], HarnessError> {
    Ok(Sha256::digest(serde_json::to_vec(value)?).into())
}
fn parse_digest(value: &str) -> Result<[u8; 32], HarnessError> {
    if value.len() != 64 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(HarnessError::InvalidRuntimeDigest);
    }
    let mut output = [0u8; 32];
    for (index, byte) in output.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)
            .map_err(|_| HarnessError::InvalidRuntimeDigest)?;
    }
    Ok(output)
}

#[derive(Debug, Error)]
pub enum HarnessError {
    #[error(transparent)]
    Storage(#[from] autofactum_storage::StoreError),
    #[error(transparent)]
    Github(#[from] autofactum_github_adapter::GithubAdapterError),
    #[error(transparent)]
    GithubRepository(#[from] autofactum_github_adapter::GithubRepositoryError),
    #[error(transparent)]
    GithubOutput(#[from] autofactum_github_adapter::GithubOutputError),
    #[error(transparent)]
    OpenClaw(#[from] autofactum_model_provider::openclaw_a2a::OpenClawA2aError),
    #[cfg(unix)]
    #[error(transparent)]
    LiteLlm(#[from] autofactum_model_provider::litellm::LiteLlmError),
    #[cfg(unix)]
    #[error("LiteLLM producer artifact format rejected")]
    LiteLlmArtifact,
    #[cfg(unix)]
    #[error("LiteLLM producer candidate patch rejected")]
    LiteLlmPatch,
    #[cfg(unix)]
    #[error("LiteLLM producer workflow output schema rejected")]
    LiteLlmSchema,
    #[error(transparent)]
    Workflow(#[from] autofactum_workflow_schema::WorkflowContractError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Yaml(#[from] serde_yaml::Error),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error("workflow bundle path is invalid")]
    InvalidBundlePath,
    #[error("external issue run input conflicts with its existing durable run")]
    RunInputConflict,
    #[error("Discord approval scope is not ready or allowlisted")]
    ApprovalScopeNotReady,
    #[error("GitHub workflow-source and target credential roles are not ready")]
    GithubCredentialRolesNotReady,
    #[error("isolated PR-only worker refuses workflows containing github.merge")]
    MergeOutsidePrOnlyBoundary,
    #[error("workflow node configuration is invalid")]
    InvalidNode,
    #[error("model output was not strict JSON")]
    InvalidModelOutput,
    #[cfg(unix)]
    #[error(transparent)]
    Candidate(#[from] artifact_staging::HandoffError),
    #[cfg(unix)]
    #[error("candidate validation capability does not cover the authorized scope")]
    ValidationCapabilityMismatch,
    #[cfg(unix)]
    #[error(
        "historical workflow PR is incompatible with exact publication; use a newly pinned workflow with manual pre-publication approval"
    )]
    HistoricalPublicationIncompatible,
    #[cfg(unix)]
    #[error("candidate test authorization or durable lineage did not match")]
    ArtifactIntakeDenied,
    #[cfg(unix)]
    #[error(transparent)]
    ReviewEvidence(artifact_staging::EvidenceError),
    #[cfg(unix)]
    #[error(transparent)]
    ArtifactManifest(#[from] autofactum_workflow_schema::ArtifactError),
    #[error("script runner rejected the node")]
    ScriptRejected,
    #[error("script runner returned an invalid runtime digest")]
    InvalidRuntimeDigest,
    #[error("unsupported workflow machine: {0}")]
    UnsupportedMachine(String),
}
impl HarnessError {
    pub fn safe_message(&self) -> String {
        match self {
            Self::Storage(_) => "storage operation failed".into(),
            Self::Github(_) => "GitHub issue intake failed".into(),
            Self::GithubRepository(_) => "GitHub workflow bundle read failed".into(),
            Self::GithubOutput(_) => "governed GitHub output failed".into(),
            Self::OpenClaw(
                autofactum_model_provider::openclaw_a2a::OpenClawA2aError::ResponseTooLarge,
            ) => autofactum_workflow_schema::ArtifactError::SizeExceeded
                .code()
                .into(),
            #[cfg(unix)]
            Self::LiteLlm(_) | Self::LiteLlmArtifact | Self::LiteLlmPatch | Self::LiteLlmSchema => {
                self.to_string()
            }
            Self::OpenClaw(_) => "OpenClaw A2A execution failed".into(),
            Self::InvalidModelOutput => {
                "model output did not match the JSON transport contract".into()
            }
            #[cfg(unix)]
            Self::Candidate(error) => error.to_string(),
            #[cfg(unix)]
            Self::ValidationCapabilityMismatch
            | Self::HistoricalPublicationIncompatible
            | Self::ArtifactIntakeDenied => self.to_string(),
            #[cfg(unix)]
            Self::ReviewEvidence(error) => error.to_string(),
            #[cfg(unix)]
            Self::ArtifactManifest(error) => error.code().into(),
            Self::ScriptRejected => "isolated script execution failed".into(),
            Self::Workflow(_) => "workflow contract validation failed".into(),
            Self::Json(_) | Self::Yaml(_) => "workflow serialization failed".into(),
            Self::Http(_) => "worker HTTP transport failed".into(),
            Self::InvalidBundlePath => "workflow bundle path is invalid".into(),
            Self::MergeOutsidePrOnlyBoundary => self.to_string(),
            Self::InvalidNode | Self::RunInputConflict => {
                "workflow node configuration is invalid".into()
            }
            Self::ApprovalScopeNotReady => {
                "Discord approval scope is not ready or allowlisted".into()
            }
            Self::GithubCredentialRolesNotReady => {
                "GitHub workflow-source and target credential roles are not ready".into()
            }
            Self::InvalidRuntimeDigest => "script runner runtime digest is invalid".into(),
            Self::UnsupportedMachine(_) => "workflow machine is unsupported".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    };

    use autofactum_github_adapter::{
        BranchReceipt, CommitReceipt, GithubCredentialProvider, GithubOutputError,
        GithubPullRequestReviewApi, GithubToken, GithubWriteApi, PullRequestApprovalObservation,
        PullRequestApprovalPolicy, PullRequestPlan, PullRequestReceipt, PushReceipt,
    };
    use autofactum_storage::{DiscordApprovalScopeRecord, NewBlueprintVersion, NewRun};
    use axum::{Json, Router, extract::State, routing::post};
    use serde_json::{Value, json};
    use sqlx::PgPool;

    use super::*;

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn new_issue_inputs_receive_only_ready_declared_approval_scope(pool: PgPool) {
        sqlx::query(
            "INSERT INTO discord_connection_lifecycle (connection_id, status)
             VALUES ('production', 'ready')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO discord_connections
                (id, application_id, public_key, bot_token_sha256)
             VALUES ('production', '123', $1, $2)",
        )
        .bind(vec![1_u8; 32])
        .bind(vec![2_u8; 32])
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO discord_connection_destinations
                (connection_id, guild_id, channel_id, thread_id)
             VALUES ('production', '456', '789', '')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let repository = PgRunRepository::new(pool.clone());
        let settings = AutomationSettingsRecord {
            target_repository: "example/project".into(),
            workflow_repository: "example/workflows".into(),
            workflow_path: "workflows/issue-to-pr.yaml".into(),
            workflow_ref: "main".into(),
            approval_scope: Some(DiscordApprovalScopeRecord {
                connection: "production".into(),
                guild_id: "456".into(),
                channel_id: "789".into(),
                thread_id: None,
            }),
        };
        let scoped = WorkflowBundle::parse(
            r#"
apiVersion: autofactum.dev/v1alpha1
kind: Workflow
metadata: {name: scoped-input}
spec:
  inputs:
    repository: {type: string, required: true}
    issueNumber: {type: integer, required: true}
    issue: {type: object, required: true}
    approvalScope: {type: object, required: true}
  nodes:
    - id: inspect
      machine: fixture.inspect
      output:
        schema:
          inline: {type: object}
"#,
            BTreeMap::new(),
            WorkflowSource {
                repository: "example/workflows".into(),
                commit: "a".repeat(40),
                path: "workflows/scoped.yaml".into(),
            },
        )
        .unwrap();
        let input = new_issue_run_input(
            &repository,
            &scoped,
            &settings,
            json!({"repository":"example/project","issueNumber":73,"issue":{}}),
        )
        .await
        .unwrap();
        assert_eq!(input["approvalScope"]["status"], "configured");
        assert_eq!(input["approvalScope"]["connection"], "production");
        assert_eq!(input["approvalScope"]["guildId"], "456");
        assert_eq!(input["approvalScope"]["channelId"], "789");

        let unscoped = new_issue_run_input(
            &repository,
            &bundle(),
            &settings,
            json!({"repository":"example/project","issueNumber":73}),
        )
        .await
        .unwrap();
        assert!(unscoped.get("approvalScope").is_none());

        sqlx::query(
            "UPDATE discord_connection_lifecycle
             SET status = 'disconnected' WHERE connection_id = 'production'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(matches!(
            new_issue_run_input(
                &repository,
                &scoped,
                &settings,
                json!({"repository":"example/project","issueNumber":74,"issue":{}}),
            )
            .await,
            Err(HarnessError::ApprovalScopeNotReady)
        ));
    }

    #[test]
    fn existing_run_input_preserves_only_its_original_approval_scope() {
        let base = json!({"repository":"example/project","issueNumber":73,"issue":{}});
        assert_eq!(preserve_existing_approval_scope(base.clone(), &base), base);
        let configured = json!({
            "repository":"example/project",
            "issueNumber":73,
            "issue":{},
            "approvalScope": {
                "status":"configured",
                "connection":"production",
                "guildId":"456",
                "channelId":"789"
            }
        });
        assert_eq!(
            preserve_existing_approval_scope(base, &configured),
            configured
        );
    }

    #[test]
    fn bundle_file_references_are_repository_root_relative() {
        assert_eq!(
            bundle_file_path("prompts/investigate.md").unwrap(),
            "prompts/investigate.md"
        );
        assert!(bundle_file_path("../outside.md").is_err());
        assert!(bundle_file_path("/absolute.md").is_err());
    }

    #[derive(Clone, Default)]
    struct TestCredentials {
        calls: Arc<AtomicUsize>,
    }
    impl autofactum_github_adapter::GithubWorkflowSourceCredential for TestCredentials {}
    impl autofactum_github_adapter::GithubTargetPublicationCredential for TestCredentials {}

    impl GithubCredentialProvider for TestCredentials {
        async fn resolve(&self, _: &str) -> Result<GithubToken, GithubOutputError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(GithubToken::new("test-token".into()))
        }
    }

    #[derive(Clone)]
    struct TestGithub {
        calls: Arc<AtomicUsize>,
        approved: Arc<AtomicBool>,
    }
    impl GithubWriteApi for TestGithub {
        async fn ensure_branch(
            &self,
            _: &GithubToken,
            _: &PullRequestPlan,
        ) -> Result<BranchReceipt, GithubOutputError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(BranchReceipt {
                head_sha: "a".repeat(40),
                request_ids: vec!["branch".into()],
            })
        }
        async fn ensure_commit(
            &self,
            _: &GithubToken,
            _: &PullRequestPlan,
            _: &str,
            _: &str,
        ) -> Result<CommitReceipt, GithubOutputError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(CommitReceipt {
                commit_sha: "b".repeat(40),
                request_ids: vec!["commit".into()],
            })
        }
        async fn push_branch(
            &self,
            _: &GithubToken,
            _: &PullRequestPlan,
            _: &str,
        ) -> Result<PushReceipt, GithubOutputError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(PushReceipt {
                request_ids: vec!["push".into()],
            })
        }
        async fn ensure_pull_request(
            &self,
            _: &GithubToken,
            _: &PullRequestPlan,
        ) -> Result<PullRequestReceipt, GithubOutputError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(PullRequestReceipt {
                number: 42,
                url: "https://github.com/example/project/pull/42".into(),
                request_ids: vec!["pr".into()],
            })
        }
    }

    impl GithubPullRequestReviewApi for TestGithub {
        async fn observe_pull_request_approval(
            &self,
            _: &GithubToken,
            _: &str,
            _: u64,
            expected_head_sha: &str,
            _: &PullRequestApprovalPolicy,
        ) -> Result<PullRequestApprovalObservation, GithubOutputError> {
            let approved = self.approved.load(Ordering::SeqCst);
            Ok(PullRequestApprovalObservation {
                current_head_sha: expected_head_sha.into(),
                author_login: "autofactum[bot]".into(),
                author_account_type: "Bot".into(),
                state: "open".into(),
                draft: false,
                approvals: u32::from(approved),
                changes_requested: false,
                checks_passed: true,
                satisfied: approved,
                reason: if approved {
                    "approved".into()
                } else {
                    "insufficient_approvals".into()
                },
            })
        }
    }

    #[derive(Clone)]
    struct A2aState {
        calls: Arc<AtomicUsize>,
    }
    async fn a2a(State(state): State<A2aState>, Json(body): Json<Value>) -> Json<Value> {
        state.calls.fetch_add(1, Ordering::SeqCst);
        let message = &body["params"]["message"];
        let message_id = message["messageId"].as_str().unwrap();
        let text = message["parts"][0]["text"].as_str().unwrap();
        let output = if text == "Reply with exactly OPENCLAW_READY. Do not use tools." {
            "OPENCLAW_READY".to_owned()
        } else if message_id.ends_with("-investigate") {
            json!({"summary": "investigated"}).to_string()
        } else if message_id.ends_with("-plan") {
            json!({"summary": "planned"}).to_string()
        } else {
            json!({"summary": "Document dogfood operations", "files": [{
                "path": "docs/DOGFOOD.md", "changeType": "added", "content": "# Dogfood\n"
            }]})
            .to_string()
        };
        Json(json!({"jsonrpc":"2.0","id":message_id,"result":{"task":{
            "id":format!("task-{message_id}"),"contextId":message["contextId"].as_str().unwrap_or("probe-context"),
            "status":{"state":"TASK_STATE_COMPLETED"},"artifacts":[{"parts":[{"text":output}]}]
        }}}))
    }

    async fn runner(Json(body): Json<Value>) -> Json<Value> {
        assert_eq!(
            body["input"]["change"]["files"][0]["path"],
            "docs/DOGFOOD.md"
        );
        Json(json!({"output":{"status":"passed"},"runtime_sha256":"11".repeat(32)}))
    }

    async fn mock_services() -> (String, String, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let a2a_app = Router::new()
            .route("/a2a/v1", post(a2a))
            .with_state(A2aState {
                calls: calls.clone(),
            });
        let a2a_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let a2a_address = a2a_listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(a2a_listener, a2a_app).await.unwrap() });
        let runner_app = Router::new().route("/execute", post(runner));
        let runner_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let runner_address = runner_listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(runner_listener, runner_app).await.unwrap() });
        (
            format!("http://{a2a_address}/a2a/v1"),
            format!("http://{runner_address}"),
            calls,
        )
    }

    fn bundle() -> WorkflowBundle {
        WorkflowBundle::parse(r#"
apiVersion: autofactum.dev/v1alpha1
kind: Workflow
metadata: {name: dogfood-test}
spec:
  inputs:
    repository: {type: string, required: true}
    issueNumber: {type: integer, required: true}
  nodes:
    - id: investigate
      machine: openclaw.a2a
      prompt: {inline: investigate}
      output: {schema: {inline: {type: object, additionalProperties: false, required: [summary], properties: {summary: {type: string}}}}}
    - id: plan
      machine: openclaw.a2a
      needs: [investigate]
      prompt: {inline: plan}
      with: {investigation: '${{ nodes.investigate.output }}'}
      output: {schema: {inline: {type: object, additionalProperties: false, required: [summary], properties: {summary: {type: string}}}}}
    - id: implement
      machine: openclaw.a2a
      needs: [plan]
      prompt: {inline: implement}
      with: {plan: '${{ nodes.plan.output }}'}
      output:
        schema:
          inline:
            type: object
            required: [summary, files]
            properties:
              summary: {type: string}
              files: {type: array, items: {type: object, required: [path, changeType, content], properties: {path: {type: string}, changeType: {type: string}, content: {type: string}}}}
    - id: test
      machine: script.python
      needs: [implement]
      script: {source: {inline: 'print("unused")'}}
      with: {change: '${{ nodes.implement.output }}'}
      output: {schema: {inline: {type: object, required: [status], properties: {status: {const: passed}}}}}
    - id: propose
      machine: github.pull-request
      needs: [implement, test]
      approval: {policy: github.pull-request-review, requiredApprovals: 1, requireStatusChecks: false, allowDraft: false}
      with: {repository: '${{ inputs.repository }}', change: '${{ nodes.implement.output }}', verification: '${{ nodes.test.output }}'}
      output: {schema: {inline: {type: object, required: [url, number, headSha], properties: {url: {type: string}, number: {type: integer}, headSha: {type: string}}}}}
    - id: lineage
      machine: autofactum.lineage
      needs: [propose]
      output: {schema: {inline: {type: object, required: [runId, eventCount], properties: {runId: {type: string}, eventCount: {type: integer}}}}}
"#, BTreeMap::new(), WorkflowSource { repository: "example/workflows".into(), commit: "c".repeat(40), path: "workflows/test.yaml".into() }).unwrap()
    }

    #[test]
    fn isolated_pr_only_accepts_pr_workflow_and_rejects_merge_even_after_pr() {
        let mut workflow = bundle().workflow;
        validate_merge_boundary(true, &workflow).unwrap();
        let mut merge = workflow.spec.nodes.last().unwrap().clone();
        merge.id = "merge".into();
        merge.machine = "github.merge".into();
        merge.needs = vec!["propose".into()];
        workflow.spec.nodes.push(merge);
        validate_merge_boundary(false, &workflow).unwrap();
        assert!(matches!(
            validate_merge_boundary(true, &workflow),
            Err(HarnessError::MergeOutsidePrOnlyBoundary)
        ));
    }

    fn harness(
        repository: PgRunRepository,
        credentials: Arc<TestCredentials>,
        github: Arc<TestGithub>,
        openclaw: OpenClawA2aService,
        runner_url: &str,
    ) -> Harness<TestGithub, TestCredentials, TestCredentials> {
        Harness {
            enforce_stored_credential_roles: false,
            reader: GithubRepositoryReader::new(credentials.clone()).unwrap(),
            intake: CredentialedGithubIssueIntake::new(
                credentials.clone(),
                repository.clone(),
                "http://factory.invalid".into(),
            ),
            output: GovernedGithubOutput::new(github, credentials.clone(), repository.clone()),
            repository,
            openclaw,
            #[cfg(unix)]
            litellm: None,
            runner: ScriptRunnerClient::new(runner_url.into()).unwrap(),
            #[cfg(unix)]
            candidate_provision: None,
            #[cfg(unix)]
            exact_output: artifact_staging::GithubArtifactPrProvider::new(credentials).unwrap(),
        }
    }

    #[test]
    fn credential_role_readiness_rejects_every_missing_or_unsafe_shape() {
        let settings = AutomationSettingsRecord {
            target_repository: "example/project".into(),
            workflow_repository: "example/workflows".into(),
            workflow_path: "workflows/test.yaml".into(),
            workflow_ref: "main".into(),
            approval_scope: None,
        };
        let source = GithubWorkflowSourceAppConnectionRecord {
            app_id: 1,
            app_slug: "source".into(),
            installation_id: Some(11),
            repositories: vec![settings.workflow_repository.clone()],
            pem_sha256: [1; 32],
        };
        let target = GithubAppConnectionRecord {
            app_id: 2,
            app_slug: "target".into(),
            installation_id: Some(22),
            repositories: vec![settings.target_repository.clone()],
            pem_sha256: [2; 32],
        };
        assert!(stored_credential_roles_are_ready(
            &source, &target, &settings
        ));
        let mut unsafe_source = source.clone();
        unsafe_source.installation_id = None;
        assert!(!stored_credential_roles_are_ready(
            &unsafe_source,
            &target,
            &settings
        ));
        unsafe_source = source.clone();
        unsafe_source.repositories.clear();
        assert!(!stored_credential_roles_are_ready(
            &unsafe_source,
            &target,
            &settings
        ));
        unsafe_source = source.clone();
        unsafe_source.app_id = target.app_id;
        assert!(!stored_credential_roles_are_ready(
            &unsafe_source,
            &target,
            &settings
        ));
        unsafe_source = source.clone();
        unsafe_source.pem_sha256 = target.pem_sha256;
        assert!(!stored_credential_roles_are_ready(
            &unsafe_source,
            &target,
            &settings
        ));
        let mut unsafe_target = target.clone();
        unsafe_target.installation_id = None;
        assert!(!stored_credential_roles_are_ready(
            &source,
            &unsafe_target,
            &settings
        ));
        unsafe_target = target.clone();
        unsafe_target.repositories.clear();
        assert!(!stored_credential_roles_are_ready(
            &source,
            &unsafe_target,
            &settings
        ));
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn moved_source_ref_does_not_rebind_an_existing_run(pool: PgPool) {
        let repository = PgRunRepository::new(pool);
        let original = bundle();
        let mut moved = original.clone();
        moved.source.commit = "d".repeat(40);
        let original_definition = serde_json::to_value(&original).unwrap();
        let moved_definition = serde_json::to_value(&moved).unwrap();
        let original_id = BlueprintVersionId::new();
        let moved_id = BlueprintVersionId::new();
        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: original_id,
                name: "pinned-source".into(),
                version: original.source.commit.clone(),
                definition: original_definition.clone(),
                content_sha256: digest_json(&original_definition).unwrap(),
            })
            .await
            .unwrap();
        let run_id = RunId::new();
        repository
            .create_run(&NewRun {
                id: run_id,
                blueprint_version_id: original_id,
                input: json!({}),
                input_sha256: digest_json(&json!({})).unwrap(),
            })
            .await
            .unwrap();
        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: moved_id,
                name: "pinned-source".into(),
                version: moved.source.commit.clone(),
                definition: moved_definition.clone(),
                content_sha256: digest_json(&moved_definition).unwrap(),
            })
            .await
            .unwrap();

        let run = repository.load_run(run_id).await.unwrap();
        assert_eq!(run.blueprint_version_id, original_id);
        let pinned = repository
            .load_blueprint_version(run.blueprint_version_id)
            .await
            .unwrap();
        assert_eq!(pinned.definition, original_definition);
        assert_ne!(pinned.definition, moved_definition);
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn missing_source_role_stops_before_provider_calls_or_run_changes(pool: PgPool) {
        let repository = PgRunRepository::new(pool.clone());
        repository
            .save_automation_settings(&AutomationSettingsRecord {
                target_repository: "example/project".into(),
                workflow_repository: "example/workflows".into(),
                workflow_path: "workflows/test.yaml".into(),
                workflow_ref: "main".into(),
                approval_scope: None,
            })
            .await
            .unwrap();
        let pinned = bundle();
        let blueprint = BlueprintVersionId::new();
        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: blueprint,
                name: "pinned".into(),
                version: pinned.source.commit.clone(),
                definition: serde_json::to_value(&pinned).unwrap(),
                content_sha256: digest_json(&serde_json::to_value(&pinned).unwrap()).unwrap(),
            })
            .await
            .unwrap();
        let existing_run = RunId::new();
        repository
            .create_run(&NewRun {
                id: existing_run,
                blueprint_version_id: blueprint,
                input: json!({}),
                input_sha256: digest_json(&json!({})).unwrap(),
            })
            .await
            .unwrap();
        let before = repository.load_run(existing_run).await.unwrap();

        let (a2a_url, runner_url, a2a_calls) = mock_services().await;
        let directory = tempfile::tempdir().unwrap();
        let openclaw =
            OpenClawA2aService::new(repository.clone(), directory.path().join("a2a-token"));
        openclaw
            .configure(a2a_url, "restricted".into(), "test-peer-token".into())
            .await
            .unwrap();
        let a2a_calls_before_tick = a2a_calls.load(Ordering::SeqCst);
        let credentials = Arc::new(TestCredentials::default());
        let provider_calls = credentials.calls.clone();
        let github_calls = Arc::new(AtomicUsize::new(0));
        let mut harness = harness(
            repository.clone(),
            credentials,
            Arc::new(TestGithub {
                calls: github_calls.clone(),
                approved: Arc::new(AtomicBool::new(false)),
            }),
            openclaw,
            &runner_url,
        );
        harness.enforce_stored_credential_roles = true;
        assert!(matches!(
            harness.tick().await,
            Err(HarnessError::GithubCredentialRolesNotReady)
        ));
        assert_eq!(provider_calls.load(Ordering::SeqCst), 0);
        assert_eq!(github_calls.load(Ordering::SeqCst), 0);
        assert_eq!(a2a_calls.load(Ordering::SeqCst), a2a_calls_before_tick);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM external_work_items")
                .fetch_one(&pool)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM workflow_runs")
                .fetch_one(&pool)
                .await
                .unwrap(),
            1
        );
        assert_eq!(repository.load_run(existing_run).await.unwrap(), before);
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn complete_graph_resumes_at_pull_request_approval_without_duplicate_effects(
        pool: PgPool,
    ) {
        let repository = PgRunRepository::new(pool);
        let bundle = bundle();
        let definition = serde_json::to_value(&bundle).unwrap();
        let blueprint_id = BlueprintVersionId::new();
        let run_id = RunId::new();
        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: blueprint_id,
                name: "dogfood-test".into(),
                version: bundle.source.commit.clone(),
                definition,
                content_sha256: [7; 32],
            })
            .await
            .unwrap();
        let input = json!({"repository":"example/project","issueNumber":28,"issue":{"title":"guide","body":"untrusted"}});
        repository
            .create_run(&NewRun {
                id: run_id,
                blueprint_version_id: blueprint_id,
                input: input.clone(),
                input_sha256: [8; 32],
            })
            .await
            .unwrap();

        let (a2a_url, runner_url, a2a_calls) = mock_services().await;
        let directory = tempfile::tempdir().unwrap();
        let service =
            OpenClawA2aService::new(repository.clone(), directory.path().join("a2a-token"));
        service
            .configure(a2a_url, "restricted".into(), "test-peer-token".into())
            .await
            .unwrap();
        let credentials = Arc::new(TestCredentials::default());
        let github_calls = Arc::new(AtomicUsize::new(0));
        let approved = Arc::new(AtomicBool::new(false));
        let github = Arc::new(TestGithub {
            calls: github_calls.clone(),
            approved: approved.clone(),
        });
        let first = harness(
            repository.clone(),
            credentials.clone(),
            github.clone(),
            service,
            &runner_url,
        );

        for _ in 0..10 {
            let run = repository.load_run(run_id).await.unwrap();
            if run.status == RunStatus::WaitingForPullRequestApproval {
                break;
            }
            assert!(first.advance_run(run, &bundle).await.unwrap());
        }
        assert!(
            repository
                .list_pending_approvals()
                .await
                .unwrap()
                .is_empty()
        );
        let gates = repository
            .list_waiting_pull_request_approval_gates()
            .await
            .unwrap();
        assert_eq!(gates.len(), 1);
        assert_eq!(gates[0].node_id, "propose");
        assert_eq!(gates[0].expected_head_sha, "b".repeat(40));
        assert_eq!(github_calls.load(Ordering::SeqCst), 4);

        let restarted_service =
            OpenClawA2aService::new(repository.clone(), directory.path().join("a2a-token"));
        let restarted = harness(
            repository.clone(),
            credentials,
            github,
            restarted_service,
            &runner_url,
        );
        let waiting = repository.load_run(run_id).await.unwrap();
        assert!(!restarted.advance_run(waiting, &bundle).await.unwrap());
        assert_eq!(github_calls.load(Ordering::SeqCst), 4);
        approved.store(true, Ordering::SeqCst);
        for _ in 0..10 {
            let run = repository.load_run(run_id).await.unwrap();
            if run.status == RunStatus::Succeeded {
                break;
            }
            assert!(restarted.advance_run(run, &bundle).await.unwrap());
        }
        assert_eq!(
            repository.load_run(run_id).await.unwrap().status,
            RunStatus::Succeeded
        );
        assert_eq!(github_calls.load(Ordering::SeqCst), 4);
        assert_eq!(a2a_calls.load(Ordering::SeqCst), 4);
        let events = repository.load_events(run_id).await.unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "pull_request_approval.requested")
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "pull_request_approval.satisfied")
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "node.started")
                .count(),
            6
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "node.succeeded")
                .count(),
            6
        );
        let executions = repository.load_node_executions(run_id).await.unwrap();
        assert!(
            executions
                .iter()
                .all(|node| node.output_schema_sha256.is_some())
        );
        assert!(
            executions
                .iter()
                .find(|node| node.node_id == "test")
                .unwrap()
                .runtime_sha256
                .is_some()
        );
    }
}
