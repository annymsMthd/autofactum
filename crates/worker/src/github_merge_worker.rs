use std::collections::{BTreeSet, HashMap};

use autofactum_domain::{RunId, RunStatus};
use autofactum_github_adapter::{
    GithubCredentialProvider, GithubMergeApi, GithubMergeError, GithubMergePolicy,
    StoredGithubMergeCredentialProvider,
};
use autofactum_storage::{NodeExecutionStatus, PgRunRepository, StoreError};
use autofactum_workflow_schema::{GithubMergeConfig, WorkflowBundle, validate_registered_node};
use serde_json::json;
use sqlx::{PgPool, Row};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GithubMergeTickOutcome {
    Idle,
    Advanced,
}

#[allow(async_fn_in_trait)]
pub trait MergeCredentialProvider: GithubCredentialProvider {
    async fn provider_subject(
        &self,
    ) -> Result<String, autofactum_github_adapter::GithubOutputError>;
}

impl MergeCredentialProvider for StoredGithubMergeCredentialProvider {
    async fn provider_subject(
        &self,
    ) -> Result<String, autofactum_github_adapter::GithubOutputError> {
        self.provider_subject().await
    }
}

pub struct GithubMergeWorker<M, C> {
    repository: PgRunRepository,
    pool: PgPool,
    api: M,
    credentials: C,
}

impl<M, C> GithubMergeWorker<M, C>
where
    M: GithubMergeApi,
    C: MergeCredentialProvider,
{
    pub fn new(repository: PgRunRepository, pool: PgPool, api: M, credentials: C) -> Self {
        Self {
            repository,
            pool,
            api,
            credentials,
        }
    }

    pub async fn tick(&self) -> Result<GithubMergeTickOutcome, GithubMergeWorkerError> {
        if self.reconcile_one().await? {
            return Ok(GithubMergeTickOutcome::Advanced);
        }
        if self.execute_one().await? {
            return Ok(GithubMergeTickOutcome::Advanced);
        }
        Ok(GithubMergeTickOutcome::Idle)
    }

    async fn execute_one(&self) -> Result<bool, GithubMergeWorkerError> {
        for run in self.repository.list_active_runs(50).await? {
            if run.status != RunStatus::Running {
                continue;
            }
            let pinned = self
                .repository
                .load_blueprint_version(run.blueprint_version_id)
                .await?;
            if !contains_github_merge_node(&pinned.definition) {
                continue;
            }
            let bundle: WorkflowBundle = serde_json::from_value(pinned.definition)?;
            if autofactum_worker::candidate_workflow(&bundle) {
                continue;
            }
            let executions = self.repository.load_node_executions(run.id).await?;
            let by_id = executions
                .iter()
                .map(|item| (item.node_id.as_str(), item))
                .collect::<HashMap<_, _>>();
            let outputs = executions
                .iter()
                .filter_map(|item| {
                    item.output
                        .clone()
                        .map(|output| (item.node_id.clone(), output))
                })
                .collect::<HashMap<_, _>>();
            let candidate = bundle.workflow.spec.nodes.iter().find(|node| {
                node.machine == "github.merge"
                    && matches!(
                        by_id.get(node.id.as_str()).map(|item| item.status),
                        Some(NodeExecutionStatus::Pending)
                    )
                    && node.needs.iter().all(|dependency| {
                        matches!(
                            by_id.get(dependency.as_str()).map(|item| item.status),
                            Some(NodeExecutionStatus::Succeeded)
                        )
                    })
            });
            let Some(node) = candidate else {
                continue;
            };
            let resolved = bundle.resolve_with(node, &run.input, &outputs)?;
            validate_registered_node("github.merge", &resolved)?;
            let config: GithubMergeConfig = serde_json::from_value(resolved)?;
            let factory_id = self.repository.factory_id().await?.into_uuid();
            let attestation = sqlx::query(
                "SELECT id, repository, pull_request_number, expected_head_sha,
                        human_identity_id, decision
                 FROM approval_attestations
                 WHERE factory_id = $1 AND run_id = $2 AND node_id = $3",
            )
            .bind(factory_id)
            .bind(run.id.into_uuid())
            .bind(&config.approval_node_id)
            .fetch_optional(&self.pool)
            .await?;
            let Some(attestation) = attestation else {
                self.record_waiting_mismatch(run.id, &node.id, "approval_missing")
                    .await?;
                continue;
            };
            let decision: String = attestation.try_get("decision")?;
            if decision != "approve" {
                self.fail_precondition(run.id, &node.id, "approval_rejected")
                    .await?;
                return Ok(true);
            }
            let attestation_id: Uuid = attestation.try_get("id")?;
            let attestation_repository: Option<String> = attestation.try_get("repository")?;
            let attestation_number: Option<i64> = attestation.try_get("pull_request_number")?;
            let attestation_head: Option<String> = attestation.try_get("expected_head_sha")?;
            if attestation_repository.as_deref() != Some(config.repository.as_str())
                || attestation_number != i64::try_from(config.pull_request_number).ok()
                || attestation_head.as_deref() != Some(config.expected_head_sha.as_str())
            {
                self.fail_precondition(run.id, &node.id, "approval_subject_mismatch")
                    .await?;
                return Ok(true);
            }
            let human_identity_id: Uuid = attestation.try_get("human_identity_id")?;
            let active_link: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM provider_identity_links
                 WHERE factory_id = $1 AND human_identity_id = $2
                   AND lifecycle_state = 'active'
                   AND verification_provenance IS NOT NULL AND verified_at IS NOT NULL)",
            )
            .bind(factory_id)
            .bind(human_identity_id)
            .fetch_one(&self.pool)
            .await?;
            if !active_link {
                self.fail_precondition(run.id, &node.id, "identity_not_active")
                    .await?;
                return Ok(true);
            }
            let merge_subject = self.credentials.provider_subject().await?;
            let merge_linked_to_approver: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM provider_identity_links
                 WHERE factory_id = $1 AND provider = 'github' AND provider_subject = $2
                   AND human_identity_id = $3 AND lifecycle_state = 'active')",
            )
            .bind(factory_id)
            .bind(&merge_subject)
            .bind(human_identity_id)
            .fetch_one(&self.pool)
            .await?;
            if merge_linked_to_approver {
                self.fail_precondition(run.id, &node.id, "merge_identity_conflict")
                    .await?;
                return Ok(true);
            }
            let token = self.credentials.resolve(&config.repository).await?;
            let policy = GithubMergePolicy {
                required_checks: config
                    .required_checks
                    .iter()
                    .cloned()
                    .collect::<BTreeSet<_>>(),
            };
            let observation = self
                .api
                .observe_merge_candidate(
                    &token,
                    &config.repository,
                    config.pull_request_number,
                    &config.expected_head_sha,
                    &policy,
                )
                .await?;
            if observation.author_login == merge_subject {
                self.fail_precondition(run.id, &node.id, "merge_identity_conflict")
                    .await?;
                return Ok(true);
            }
            let author_human: Option<Uuid> = sqlx::query_scalar(
                "SELECT human_identity_id FROM provider_identity_links
                 WHERE factory_id = $1 AND provider = 'github' AND provider_subject = $2
                   AND lifecycle_state = 'active' AND verification_provenance IS NOT NULL
                   AND verified_at IS NOT NULL",
            )
            .bind(factory_id)
            .bind(&observation.author_login)
            .fetch_optional(&self.pool)
            .await?;
            if author_human == Some(human_identity_id) {
                self.fail_precondition(run.id, &node.id, "pull_request_author")
                    .await?;
                return Ok(true);
            }
            if !observation.eligible {
                self.fail_precondition(run.id, &node.id, &observation.reason)
                    .await?;
                return Ok(true);
            }
            self.repository.claim_node(run.id, &node.id).await?;
            let schema = bundle.output_schema_digest(node)?;
            let idempotency_key = format!(
                "github-merge:{}:{}:{}",
                run.id.into_uuid(),
                node.id,
                config.expected_head_sha
            );
            let execution_id = Uuid::now_v7();
            let inserted = sqlx::query(
                "INSERT INTO github_merge_executions
                    (id, run_id, node_id, repository, pull_request_number,
                     expected_head_sha, approval_attestation_id, idempotency_key,
                     required_checks, observed_head_sha, merge_identity_subject, factory_id)
                 VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
                 ON CONFLICT (factory_id, run_id, node_id) DO NOTHING RETURNING id",
            )
            .bind(execution_id)
            .bind(run.id.into_uuid())
            .bind(&node.id)
            .bind(&config.repository)
            .bind(
                i64::try_from(config.pull_request_number)
                    .map_err(|_| GithubMergeWorkerError::InvalidConfiguration)?,
            )
            .bind(&config.expected_head_sha)
            .bind(attestation_id)
            .bind(&idempotency_key)
            .bind(serde_json::to_value(&config.required_checks)?)
            .bind(&observation.current_head_sha)
            .bind(&merge_subject)
            .bind(factory_id)
            .fetch_optional(&self.pool)
            .await?
            .is_some();
            if !inserted {
                return Ok(true);
            }
            let submitting = sqlx::query(
                "UPDATE github_merge_executions
                 SET status='submitting', submitted_at=now(), updated_at=now()
                 WHERE factory_id=$1 AND id=$2 AND status='reserved' RETURNING id",
            )
            .bind(factory_id)
            .bind(execution_id)
            .fetch_optional(&self.pool)
            .await?;
            if submitting.is_none() {
                return Ok(true);
            }
            match self
                .api
                .merge_exact_head(
                    &token,
                    &config.repository,
                    config.pull_request_number,
                    &config.expected_head_sha,
                )
                .await
            {
                Ok(receipt) => {
                    self.complete_merge(
                        execution_id,
                        run.id,
                        &node.id,
                        &config,
                        &receipt.merge_commit_sha,
                        receipt.provider_request_id.as_deref(),
                        &schema,
                    )
                    .await?;
                }
                Err(_) => {
                    sqlx::query("UPDATE github_merge_executions SET status='uncertain', mismatch_reason='provider_outcome_uncertain', updated_at=now() WHERE factory_id=$1 AND id=$2 AND status='submitting'")
                        .bind(factory_id).bind(execution_id).execute(&self.pool).await?;
                }
            }
            return Ok(true);
        }
        Ok(false)
    }

    async fn reconcile_one(&self) -> Result<bool, GithubMergeWorkerError> {
        let factory_id = self.repository.factory_id().await?.into_uuid();
        let row = sqlx::query(
            "SELECT id, run_id, node_id, repository, pull_request_number,
                    expected_head_sha, required_checks, status
             FROM github_merge_executions
             WHERE factory_id = $1
               AND status IN ('reserved','submitting','uncertain','reconciling')
             ORDER BY updated_at,id LIMIT 1",
        )
        .bind(factory_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let execution_id: Uuid = row.try_get("id")?;
        let run_id = RunId::from_uuid(row.try_get("run_id")?);
        let node_id: String = row.try_get("node_id")?;
        let repository: String = row.try_get("repository")?;
        let number = u64::try_from(row.try_get::<i64, _>("pull_request_number")?)
            .map_err(|_| GithubMergeWorkerError::InvalidConfiguration)?;
        let expected_head: String = row.try_get("expected_head_sha")?;
        let required_checks: Vec<String> = serde_json::from_value(row.try_get("required_checks")?)?;
        let status: String = row.try_get("status")?;
        let token = self.credentials.resolve(&repository).await?;
        let policy = GithubMergePolicy {
            required_checks: required_checks.iter().cloned().collect(),
        };
        let observation = self
            .api
            .observe_merge_candidate(&token, &repository, number, &expected_head, &policy)
            .await?;
        let pinned = self
            .repository
            .load_blueprint_version(self.repository.load_run(run_id).await?.blueprint_version_id)
            .await?;
        let bundle: WorkflowBundle = serde_json::from_value(pinned.definition)?;
        let node = bundle
            .workflow
            .spec
            .nodes
            .iter()
            .find(|node| node.id == node_id)
            .ok_or(GithubMergeWorkerError::InvalidConfiguration)?;
        let schema = bundle.output_schema_digest(node)?;
        let config = GithubMergeConfig {
            contract_version: autofactum_workflow_schema::NODE_CONTRACT_VERSION.into(),
            repository,
            pull_request_number: number,
            expected_head_sha: expected_head,
            approval_node_id: String::new(),
            required_checks,
            require_status_checks: true,
            allow_draft: false,
        };
        if status == "reserved" {
            if !observation.eligible {
                sqlx::query(
                    "UPDATE github_merge_executions
                     SET status='failed', mismatch_reason=$3, failure_reason=$3, updated_at=now()
                     WHERE factory_id=$1 AND id=$2 AND status='reserved'",
                )
                .bind(factory_id)
                .bind(execution_id)
                .bind(&observation.reason)
                .execute(&self.pool)
                .await?;
                self.repository
                    .fail_node(run_id, &node_id, &observation.reason)
                    .await?;
                return Ok(true);
            }
            let claimed = sqlx::query(
                "UPDATE github_merge_executions
                 SET status='submitting', submitted_at=now(), updated_at=now()
                 WHERE factory_id=$1 AND id=$2 AND status='reserved' RETURNING id",
            )
            .bind(factory_id)
            .bind(execution_id)
            .fetch_optional(&self.pool)
            .await?;
            if claimed.is_none() {
                return Ok(true);
            }
            match self
                .api
                .merge_exact_head(
                    &token,
                    &config.repository,
                    config.pull_request_number,
                    &config.expected_head_sha,
                )
                .await
            {
                Ok(receipt) => {
                    self.complete_merge(
                        execution_id,
                        run_id,
                        &node_id,
                        &config,
                        &receipt.merge_commit_sha,
                        receipt.provider_request_id.as_deref(),
                        &schema,
                    )
                    .await?;
                }
                Err(_) => {
                    sqlx::query(
                        "UPDATE github_merge_executions
                         SET status='uncertain', mismatch_reason='provider_outcome_uncertain',
                             updated_at=now()
                         WHERE factory_id=$1 AND id=$2 AND status='submitting'",
                    )
                    .bind(factory_id)
                    .bind(execution_id)
                    .execute(&self.pool)
                    .await?;
                }
            }
            return Ok(true);
        }
        sqlx::query(
            "UPDATE github_merge_executions
             SET status='reconciling', reconciled_at=now(), updated_at=now()
             WHERE factory_id=$1 AND id=$2 AND status IN ('submitting','uncertain','reconciling')",
        )
        .bind(factory_id)
        .bind(execution_id)
        .execute(&self.pool)
        .await?;
        if observation.merged && observation.current_head_sha == config.expected_head_sha {
            let merge_sha = observation
                .merge_commit_sha
                .ok_or(GithubMergeWorkerError::InvalidProviderState)?;
            self.complete_merge(
                execution_id,
                run_id,
                &node_id,
                &config,
                &merge_sha,
                None,
                &schema,
            )
            .await?;
        } else {
            sqlx::query(
                "UPDATE github_merge_executions
                 SET status='failed', mismatch_reason='provider_outcome_uncertain',
                     failure_reason='provider_outcome_uncertain', updated_at=now()
                 WHERE factory_id=$1 AND id=$2",
            )
            .bind(factory_id)
            .bind(execution_id)
            .execute(&self.pool)
            .await?;
            self.repository
                .fail_node(run_id, &node_id, "GitHub merge outcome is uncertain")
                .await?;
        }
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    async fn complete_merge(
        &self,
        execution_id: Uuid,
        run_id: RunId,
        node_id: &str,
        config: &GithubMergeConfig,
        merge_sha: &str,
        provider_request_id: Option<&str>,
        schema: &[u8; 32],
    ) -> Result<(), GithubMergeWorkerError> {
        let factory_id = self.repository.factory_id().await?.into_uuid();
        let output = json!({
            "repository": config.repository,
            "pullRequestNumber": config.pull_request_number,
            "expectedHeadSha": config.expected_head_sha,
            "mergeCommitSha": merge_sha,
            "providerRequestId": provider_request_id,
        });
        let run = self.repository.load_run(run_id).await?;
        let pinned = self
            .repository
            .load_blueprint_version(run.blueprint_version_id)
            .await?;
        let bundle: WorkflowBundle = serde_json::from_value(pinned.definition)?;
        let node = bundle
            .workflow
            .spec
            .nodes
            .iter()
            .find(|node| node.id == node_id)
            .ok_or(GithubMergeWorkerError::InvalidConfiguration)?;
        bundle.validate_output(node, &output)?;
        let mut transaction = self.pool.begin().await?;
        sqlx::query("SELECT id FROM workflow_runs WHERE factory_id=$1 AND id=$2 FOR UPDATE")
            .bind(factory_id)
            .bind(run_id.into_uuid())
            .fetch_one(&mut *transaction)
            .await?;
        let merge_changed = sqlx::query(
            "UPDATE github_merge_executions
             SET status='succeeded', provider_request_id=$3, provider_receipt=$4,
                 merge_sha=$4, mismatch_reason=NULL, failure_reason=NULL,
                 completed_at=now(), updated_at=now()
             WHERE factory_id=$1 AND id=$2 AND status IN ('submitting','uncertain','reconciling')",
        )
        .bind(factory_id)
        .bind(execution_id)
        .bind(provider_request_id)
        .bind(merge_sha)
        .execute(&mut *transaction)
        .await?;
        let node_changed = sqlx::query(
            "UPDATE node_executions SET status='succeeded', output=$4,
                    output_schema_sha256=$5, updated_at=now()
             WHERE factory_id=$1 AND run_id=$2 AND node_id=$3 AND status='running'",
        )
        .bind(factory_id)
        .bind(run_id.into_uuid())
        .bind(node_id)
        .bind(&output)
        .bind(schema.as_slice())
        .execute(&mut *transaction)
        .await?;
        if merge_changed.rows_affected() != 1 || node_changed.rows_affected() != 1 {
            return Err(GithubMergeWorkerError::StateConflict);
        }
        let sequence: i64 = sqlx::query_scalar(
            "UPDATE workflow_runs
             SET next_event_sequence = GREATEST(
                     next_event_sequence,
                     (SELECT COALESCE(MAX(sequence), 0) + 1
                      FROM run_events WHERE factory_id = $1 AND run_id = $2)
                 ) + 2
             WHERE factory_id = $1 AND id = $2
             RETURNING next_event_sequence - 2",
        )
        .bind(factory_id)
        .bind(run_id.into_uuid())
        .fetch_one(&mut *transaction)
        .await?;
        sqlx::query("INSERT INTO run_events(run_id,sequence,kind,payload,factory_id) VALUES($1,$2,'github.merge.succeeded',$3,$4)")
            .bind(run_id.into_uuid()).bind(sequence).bind(json!({"node_id":node_id,"expected_head_sha":config.expected_head_sha,"merge_commit_sha":merge_sha,"provider_request_id":provider_request_id})).bind(factory_id)
            .execute(&mut *transaction).await?;
        let sequence = sequence + 1;
        sqlx::query("INSERT INTO run_events(run_id,sequence,kind,payload,factory_id) VALUES($1,$2,'node.succeeded',$3,$4)")
            .bind(run_id.into_uuid()).bind(sequence).bind(json!({"node_id":node_id,"output":output,"output_schema_sha256":hex(schema)})).bind(factory_id)
            .execute(&mut *transaction).await?;
        transaction.commit().await?;
        Ok(())
    }

    async fn fail_precondition(
        &self,
        run_id: RunId,
        node_id: &str,
        reason: &str,
    ) -> Result<(), GithubMergeWorkerError> {
        self.repository.claim_node(run_id, node_id).await?;
        self.repository.fail_node(run_id, node_id, reason).await?;
        Ok(())
    }

    async fn record_waiting_mismatch(
        &self,
        _run_id: RunId,
        _node_id: &str,
        _reason: &str,
    ) -> Result<(), GithubMergeWorkerError> {
        Ok(())
    }
}

fn hex(value: &[u8]) -> String {
    value.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn contains_github_merge_node(definition: &serde_json::Value) -> bool {
    ["/workflow/spec/nodes", "/spec/nodes", "/nodes"]
        .iter()
        .filter_map(|pointer| definition.pointer(pointer)?.as_array())
        .flatten()
        .any(|node| node.get("machine").and_then(serde_json::Value::as_str) == Some("github.merge"))
}

#[derive(Debug, Error)]
pub enum GithubMergeWorkerError {
    #[error("merge worker storage failed")]
    Store(#[from] StoreError),
    #[error("merge worker database failed")]
    Database(#[from] sqlx::Error),
    #[error("merge workflow is invalid")]
    Workflow(#[from] autofactum_workflow_schema::WorkflowContractError),
    #[error("merge node contract is invalid")]
    NodeContract(#[from] autofactum_workflow_schema::NodeContractError),
    #[error("merge JSON is invalid")]
    Json(#[from] serde_json::Error),
    #[error("merge GitHub credential failed")]
    GithubCredential(#[from] autofactum_github_adapter::GithubOutputError),
    #[error("merge GitHub request failed")]
    Github(#[from] GithubMergeError),
    #[error("merge configuration is invalid")]
    InvalidConfiguration,
    #[error("merge provider state is invalid")]
    InvalidProviderState,
    #[error("merge state conflicted")]
    StateConflict,
}

impl GithubMergeWorkerError {
    pub fn safe_message(&self) -> &'static str {
        match self {
            Self::Store(_) | Self::Database(_) => "GitHub merge storage failed",
            Self::Workflow(_)
            | Self::NodeContract(_)
            | Self::Json(_)
            | Self::InvalidConfiguration => "GitHub merge configuration is invalid",
            Self::GithubCredential(_) => "GitHub merge identity is unavailable",
            Self::Github(_) => "GitHub merge request failed",
            Self::InvalidProviderState => "GitHub merge provider state is invalid",
            Self::StateConflict => "GitHub merge state conflicted",
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use autofactum_domain::{BlueprintVersionId, RunStatus};
    use autofactum_github_adapter::{GithubMergeObservation, GithubMergeReceipt, GithubToken};
    use autofactum_storage::{NewBlueprintVersion, NewRun};
    use autofactum_workflow_schema::WorkflowSource;
    use sha2::{Digest, Sha256};

    use super::*;

    #[derive(Clone)]
    struct TestCredentials;

    impl GithubCredentialProvider for TestCredentials {
        async fn resolve(
            &self,
            _: &str,
        ) -> Result<GithubToken, autofactum_github_adapter::GithubOutputError> {
            Ok(GithubToken::new("generated-runtime-token".into()))
        }
    }

    impl MergeCredentialProvider for TestCredentials {
        async fn provider_subject(
            &self,
        ) -> Result<String, autofactum_github_adapter::GithubOutputError> {
            Ok("merge-app[bot]".into())
        }
    }

    #[derive(Clone)]
    struct TestMergeApi {
        merge_calls: Arc<AtomicUsize>,
        stale: bool,
        ambiguous: bool,
    }

    impl GithubMergeApi for TestMergeApi {
        async fn observe_merge_candidate(
            &self,
            _: &GithubToken,
            _: &str,
            _: u64,
            expected_head_sha: &str,
            _: &GithubMergePolicy,
        ) -> Result<GithubMergeObservation, GithubMergeError> {
            let submitted = self.merge_calls.load(Ordering::SeqCst) > 0;
            Ok(GithubMergeObservation {
                current_head_sha: if self.stale {
                    "e".repeat(40)
                } else {
                    expected_head_sha.into()
                },
                author_login: "human-author".into(),
                state: "open".into(),
                draft: false,
                merged: self.ambiguous && submitted,
                merge_commit_sha: (self.ambiguous && submitted).then(|| "f".repeat(40)),
                checks: BTreeMap::from([("rust".into(), "success".into())]),
                eligible: !(self.stale || self.ambiguous && submitted),
                reason: if self.stale {
                    "head_changed"
                } else if self.ambiguous && submitted {
                    "already_merged"
                } else {
                    "eligible"
                }
                .into(),
            })
        }

        async fn merge_exact_head(
            &self,
            _: &GithubToken,
            _: &str,
            _: u64,
            _: &str,
        ) -> Result<GithubMergeReceipt, GithubMergeError> {
            self.merge_calls.fetch_add(1, Ordering::SeqCst);
            if self.ambiguous {
                Err(GithubMergeError::ProviderRejected(503))
            } else {
                Ok(GithubMergeReceipt {
                    provider_request_id: Some("request-1".into()),
                    merge_commit_sha: "f".repeat(40),
                })
            }
        }
    }

    fn bundle() -> WorkflowBundle {
        WorkflowBundle::parse(
            &format!(
                r#"
apiVersion: autofactum.dev/v1alpha1
kind: Workflow
metadata: {{name: merge-test}}
spec:
  inputs: {{}}
  nodes:
    - id: approve
      machine: gate.human-approval
      with:
        contractVersion: autofactum.dev/v1alpha1
        policyVersion: operator/v1
        adapters: [discord]
        requiredApprovals: 1
        actionSha256: '{}'
        repository: example/project
        pullRequestNumber: 42
        expectedHeadSha: '{}'
        discord:
          connection: production
          guildId: '456'
          channelId: '789'
      output:
        schema:
          inline: {{type: object}}
    - id: merge
      needs: [approve]
      machine: github.merge
      with:
        contractVersion: autofactum.dev/v1alpha1
        repository: example/project
        pullRequestNumber: 42
        expectedHeadSha: '{}'
        approvalNodeId: approve
        requiredChecks: [rust]
        requireStatusChecks: true
        allowDraft: false
      output:
        schema:
          inline:
            type: object
            required: [repository, pullRequestNumber, expectedHeadSha, mergeCommitSha]
            properties:
              repository: {{type: string}}
              pullRequestNumber: {{type: integer}}
              expectedHeadSha: {{type: string}}
              mergeCommitSha: {{type: string}}
              providerRequestId: {{type: [string, 'null']}}
"#,
                "ab".repeat(32),
                "cd".repeat(20),
                "cd".repeat(20)
            ),
            BTreeMap::new(),
            WorkflowSource {
                repository: "example/workflows".into(),
                commit: "a".repeat(40),
                path: "workflows/merge.yaml".into(),
            },
        )
        .unwrap()
    }

    async fn prepared(pool: PgPool) -> (PgRunRepository, RunId) {
        let repository = PgRunRepository::new(pool.clone());
        let bundle = bundle();
        let blueprint_id = BlueprintVersionId::new();
        let run_id = RunId::new();
        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: blueprint_id,
                name: "merge-test".into(),
                version: run_id.into_uuid().to_string(),
                definition: serde_json::to_value(&bundle).unwrap(),
                content_sha256: Sha256::digest(run_id.into_uuid().as_bytes()).into(),
            })
            .await
            .unwrap();
        repository
            .create_run(&NewRun {
                id: run_id,
                blueprint_version_id: blueprint_id,
                input: json!({}),
                input_sha256: Sha256::digest(b"{}").into(),
            })
            .await
            .unwrap();
        repository
            .initialize_nodes(run_id, &["approve".into(), "merge".into()])
            .await
            .unwrap();
        repository
            .transition_run(
                run_id,
                1,
                RunStatus::Pending,
                RunStatus::Running,
                "run.started",
                &json!({}),
            )
            .await
            .unwrap();
        repository.claim_node(run_id, "approve").await.unwrap();
        repository
            .complete_node(run_id, "approve", &json!({}))
            .await
            .unwrap();
        let human = Uuid::now_v7();
        sqlx::query("INSERT INTO human_identities(id,display_name) VALUES($1,'Operator')")
            .bind(human)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO discord_connection_lifecycle(connection_id,status)
             VALUES('production','ready')",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO provider_identity_links(provider,provider_subject,human_identity_id,connection_id,guild_id,lifecycle_state,verification_provenance,verified_at) VALUES('discord','123',$1,'production','456','active','discord.guild-member.v10',now())")
            .bind(human).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO human_approval_gates(run_id,node_id,contract_version,policy_version,subject,subject_sha256,action_sha256,repository,pull_request_number,expected_head_sha,status,satisfied_at) VALUES($1,'approve','autofactum.dev/v1alpha1','operator/v1',$2,$3,$4,'example/project',42,$5,'satisfied',now())")
            .bind(run_id.into_uuid()).bind(json!({"runId":run_id,"nodeId":"approve"})).bind([1_u8;32].as_slice()).bind([2_u8;32].as_slice()).bind("cd".repeat(20)).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO approval_attestations(id,run_id,node_id,repository,pull_request_number,expected_head_sha,subject_sha256,policy_version,human_identity_id,source_adapter,provider_subject,provider_interaction_id,decision,decided_at,subject,action_sha256,source_connection_id,source_tenant_id,source_message_id) VALUES($1,$2,'approve','example/project',42,$3,$4,'operator/v1',$5,'discord','123',$6,'approve',now(),$7,$8,'production','456','1001')")
            .bind(Uuid::now_v7()).bind(run_id.into_uuid()).bind("cd".repeat(20)).bind([1_u8;32].as_slice()).bind(human).bind(format!("interaction-{run_id:?}")).bind(json!({"runId":run_id,"nodeId":"approve"})).bind([2_u8;32].as_slice()).execute(&pool).await.unwrap();
        (repository, run_id)
    }

    #[test]
    fn non_merge_workflow_is_skipped_before_typed_validation() {
        let ordinary = json!({
            "workflow": {"spec": {"nodes": [
                {"id": "implement", "machine": "openclaw.a2a"},
                {"id": "propose", "machine": "github.pull-request"}
            ]}}
        });
        assert!(!super::contains_github_merge_node(&ordinary));
        let merge = json!({
            "workflow": {"spec": {"nodes": [
                {"id": "merge", "machine": "github.merge"}
            ]}}
        });
        assert!(super::contains_github_merge_node(&merge));
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn exact_head_merge_completes_once(pool: PgPool) {
        let (repository, run_id) = prepared(pool.clone()).await;
        let calls = Arc::new(AtomicUsize::new(0));
        let worker = GithubMergeWorker::new(
            repository.clone(),
            pool.clone(),
            TestMergeApi {
                merge_calls: calls.clone(),
                stale: false,
                ambiguous: false,
            },
            TestCredentials,
        );
        assert_eq!(
            worker.tick().await.unwrap(),
            GithubMergeTickOutcome::Advanced
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(worker.tick().await.unwrap(), GithubMergeTickOutcome::Idle);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let nodes = repository.load_node_executions(run_id).await.unwrap();
        assert_eq!(
            nodes
                .iter()
                .find(|node| node.node_id == "merge")
                .unwrap()
                .status,
            NodeExecutionStatus::Succeeded
        );
        let status: String = sqlx::query_scalar(
            "SELECT status FROM github_merge_executions WHERE run_id=$1 AND node_id='merge'",
        )
        .bind(run_id.into_uuid())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "succeeded");
        let cursor_is_current: bool = sqlx::query_scalar(
            "SELECT next_event_sequence =
                    (SELECT COALESCE(MAX(sequence), 0) + 1
                     FROM run_events WHERE run_id = $1)
             FROM workflow_runs WHERE id = $1",
        )
        .bind(run_id.into_uuid())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(cursor_is_current);
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn stale_head_never_calls_merge(pool: PgPool) {
        let (repository, run_id) = prepared(pool.clone()).await;
        let calls = Arc::new(AtomicUsize::new(0));
        let worker = GithubMergeWorker::new(
            repository.clone(),
            pool,
            TestMergeApi {
                merge_calls: calls.clone(),
                stale: true,
                ambiguous: false,
            },
            TestCredentials,
        );
        assert_eq!(
            worker.tick().await.unwrap(),
            GithubMergeTickOutcome::Advanced
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            repository.load_run(run_id).await.unwrap().status,
            RunStatus::Failed
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn ambiguous_merge_is_reconciled_without_second_write(pool: PgPool) {
        let (repository, run_id) = prepared(pool.clone()).await;
        let calls = Arc::new(AtomicUsize::new(0));
        let worker = GithubMergeWorker::new(
            repository.clone(),
            pool.clone(),
            TestMergeApi {
                merge_calls: calls.clone(),
                stale: false,
                ambiguous: true,
            },
            TestCredentials,
        );
        assert_eq!(
            worker.tick().await.unwrap(),
            GithubMergeTickOutcome::Advanced
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            worker.tick().await.unwrap(),
            GithubMergeTickOutcome::Advanced
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let status: String = sqlx::query_scalar(
            "SELECT status FROM github_merge_executions WHERE run_id=$1 AND node_id='merge'",
        )
        .bind(run_id.into_uuid())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(status, "succeeded");
    }
}
