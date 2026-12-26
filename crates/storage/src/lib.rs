use autofactum_domain::{BlueprintVersionId, FactoryId, RunId, RunStatus};
use serde::Serialize;
use serde_json::Value;
use sqlx::{PgPool, Postgres, Row, Transaction, postgres::PgPoolOptions};
use std::sync::Arc;
use thiserror::Error;
use tokio::sync::OnceCell;
use uuid::Uuid;

mod production_lines;
pub use production_lines::*;

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

#[derive(Debug, Clone)]
pub struct NewBlueprintVersion {
    pub id: BlueprintVersionId,
    pub name: String,
    pub version: String,
    pub definition: Value,
    pub content_sha256: [u8; 32],
}

#[derive(Debug, Clone)]
pub struct NewRun {
    pub id: RunId,
    pub blueprint_version_id: BlueprintVersionId,
    pub input: Value,
    pub input_sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlueprintVersionRecord {
    pub id: BlueprintVersionId,
    pub name: String,
    pub version: String,
    pub definition: Value,
    pub content_sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq)]
pub struct PendingApprovalRecord {
    pub run_id: RunId,
    pub node_id: String,
    pub policy: String,
    pub action_sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq)]
pub struct PullRequestApprovalGateRecord {
    pub run_id: RunId,
    pub node_id: String,
    pub repository: String,
    pub pull_request_number: i64,
    pub pull_request_url: String,
    pub expected_head_sha: String,
    pub required_approvals: i32,
    pub require_status_checks: bool,
    pub allow_draft: bool,
    pub last_observation: Option<Value>,
}

#[derive(Debug, Clone)]
pub struct NewPullRequestApprovalGate {
    pub run_id: RunId,
    pub node_id: String,
    pub repository: String,
    pub pull_request_number: i64,
    pub pull_request_url: String,
    pub expected_head_sha: String,
    pub required_approvals: i32,
    pub require_status_checks: bool,
    pub allow_draft: bool,
    pub output: Value,
    pub output_schema_sha256: [u8; 32],
}

#[derive(Debug, Clone)]
pub struct NewExternalWorkItem {
    pub id: Uuid,
    pub provider: String,
    pub repository: String,
    pub external_id: String,
    pub issue_number: i64,
    pub title: String,
    pub body: String,
    pub labels: Value,
    pub source: Value,
    pub run_id: RunId,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ExternalWorkItemRecord {
    pub id: Uuid,
    pub provider: String,
    pub repository: String,
    pub external_id: String,
    pub issue_number: i64,
    pub title: String,
    pub body: String,
    pub labels: Value,
    pub source: Value,
    pub run_id: RunId,
    pub status_comment_sent: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProviderOperationRecord {
    pub id: Uuid,
    pub run_id: RunId,
    pub node_id: String,
    pub provider: String,
    pub idempotency_key: String,
    pub action_sha256: [u8; 32],
    pub status: String,
    pub request: Value,
    pub response: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubAppConnectionRecord {
    pub app_id: i64,
    pub app_slug: String,
    pub installation_id: Option<i64>,
    pub repositories: Vec<String>,
    pub pem_sha256: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GithubAppRole {
    WorkflowSource,
    TargetPublication,
    Merge,
}

impl GithubAppRole {
    fn as_str(self) -> &'static str {
        match self {
            Self::WorkflowSource => "workflow-source",
            Self::TargetPublication => "target-publication",
            Self::Merge => "merge",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubWorkflowSourceAppConnectionRecord {
    pub app_id: i64,
    pub app_slug: String,
    pub installation_id: Option<i64>,
    pub repositories: Vec<String>,
    pub pem_sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubMergeAppConnectionRecord {
    pub app_id: i64,
    pub app_slug: String,
    pub installation_id: i64,
    pub repositories: Vec<String>,
    pub provider_subject: String,
    pub pem_sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubMergeAppCandidateRecord {
    pub app_id: i64,
    pub app_slug: String,
    pub installation_id: Option<i64>,
    pub pem_sha256: [u8; 32],
    pub secret_suffix: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscordApprovalScopeRecord {
    pub connection: String,
    pub guild_id: String,
    pub channel_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AutomationSettingsRecord {
    pub target_repository: String,
    pub workflow_repository: String,
    pub workflow_path: String,
    pub workflow_ref: String,
    pub approval_scope: Option<DiscordApprovalScopeRecord>,
}

pub struct CandidateEvidencePublication {
    pub repository: String,
    pub pull_request_number: i64,
    pub head_sha: String,
    pub action_sha256: [u8; 32],
    pub record_sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelProviderConnectionRecord {
    pub provider: String,
    pub base_url: String,
    pub selected_model: String,
    pub secret_sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunRecord {
    pub id: RunId,
    pub blueprint_version_id: BlueprintVersionId,
    pub status: RunStatus,
    pub input: Value,
    pub input_sha256: [u8; 32],
    pub revision: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct RunEventRecord {
    pub run_id: RunId,
    pub sequence: i64,
    pub kind: String,
    pub payload: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NodeExecutionStatus {
    Pending,
    Running,
    AwaitingApproval,
    WaitingForPullRequestApproval,
    Succeeded,
    Failed,
}

impl NodeExecutionStatus {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::AwaitingApproval => "awaiting_approval",
            Self::WaitingForPullRequestApproval => "waiting_for_pull_request_approval",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
        }
    }
}

impl TryFrom<&str> for NodeExecutionStatus {
    type Error = String;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        match value {
            "pending" => Ok(Self::Pending),
            "running" => Ok(Self::Running),
            "awaiting_approval" => Ok(Self::AwaitingApproval),
            "waiting_for_pull_request_approval" => Ok(Self::WaitingForPullRequestApproval),
            "succeeded" => Ok(Self::Succeeded),
            "failed" => Ok(Self::Failed),
            _ => Err(value.to_owned()),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct NodeExecutionRecord {
    pub run_id: RunId,
    pub node_id: String,
    pub status: NodeExecutionStatus,
    pub attempt: i32,
    pub output: Option<Value>,
    pub output_schema_sha256: Option<[u8; 32]>,
    pub runtime_sha256: Option<[u8; 32]>,
}

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("database operation failed")]
    Database(#[from] sqlx::Error),
    #[error("run not found: {0:?}")]
    RunNotFound(RunId),
    #[error("stale run revision: expected {expected}, actual {actual}")]
    StaleRevision { expected: i64, actual: i64 },
    #[error("invalid run transition from {from:?} to {to:?}")]
    InvalidTransition { from: RunStatus, to: RunStatus },
    #[error("database contained invalid run status: {0}")]
    InvalidStatus(String),
    #[error("database contained an invalid sha256 digest")]
    InvalidDigest,
    #[error("node execution not found: {node_id}")]
    NodeNotFound { node_id: String },
    #[error("node execution has unexpected state for {node_id}: {status:?}")]
    NodeStateConflict {
        node_id: String,
        status: NodeExecutionStatus,
    },
    #[error("database contained invalid node execution status: {0}")]
    InvalidNodeStatus(String),
    #[error("pending approval not found or action digest did not match")]
    ApprovalMismatch,
    #[error("pull request approval gate state transition conflicted")]
    PullRequestApprovalGateConflict,
    #[error("external work item is already mapped to another run")]
    ExternalWorkItemConflict,
    #[error("provider operation conflicts with an existing action digest")]
    ProviderOperationConflict,
    #[error("database contained invalid GitHub connection data")]
    InvalidGithubConnection,
    #[error("GitHub App setup state has the wrong credential role")]
    GithubAppRoleMismatch,
    #[error("database contained invalid model provider connection data")]
    InvalidModelProviderConnection,
    #[error("blueprint version conflicts with different content")]
    BlueprintVersionConflict,
    #[error("candidate test intake does not match the durable reservation")]
    CandidateTestIntakeConflict,
    #[error("run conflicts with a different blueprint or input")]
    RunConflict,
    #[error("the enabled default Factory scope is absent or invalid")]
    FactoryScopeUnavailable,
}

pub async fn resolve_enabled_default_factory(pool: &PgPool) -> Result<FactoryId, StoreError> {
    let id: Option<Uuid> = sqlx::query_scalar(
        "SELECT id
           FROM factories
          WHERE slug = 'default' AND is_default AND enabled",
    )
    .fetch_optional(pool)
    .await?;
    id.map(FactoryId::from_uuid)
        .ok_or(StoreError::FactoryScopeUnavailable)
}

#[derive(Debug, Clone)]
pub struct PgRunRepository {
    pool: PgPool,
    factory_id: Arc<OnceCell<FactoryId>>,
}

impl PgRunRepository {
    #[must_use]
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            factory_id: Arc::new(OnceCell::new()),
        }
    }

    #[must_use]
    pub fn new_for_factory(pool: PgPool, factory_id: FactoryId) -> Self {
        Self {
            pool,
            factory_id: Arc::new(OnceCell::new_with(Some(factory_id))),
        }
    }

    pub async fn factory_id(&self) -> Result<FactoryId, StoreError> {
        self.factory_id
            .get_or_try_init(|| resolve_enabled_default_factory(&self.pool))
            .await
            .copied()
    }

    pub async fn insert_blueprint_version(
        &self,
        blueprint: &NewBlueprintVersion,
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "INSERT INTO blueprint_versions
                (id, name, version, definition, content_sha256, factory_id)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(blueprint.id.into_uuid())
        .bind(&blueprint.name)
        .bind(&blueprint.version)
        .bind(&blueprint.definition)
        .bind(blueprint.content_sha256.as_slice())
        .bind(factory_id.into_uuid())
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    pub async fn ensure_blueprint_version(
        &self,
        blueprint: &NewBlueprintVersion,
    ) -> Result<BlueprintVersionRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO blueprint_versions
                (id, name, version, definition, content_sha256, factory_id)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT DO NOTHING",
        )
        .bind(blueprint.id.into_uuid())
        .bind(&blueprint.name)
        .bind(&blueprint.version)
        .bind(&blueprint.definition)
        .bind(blueprint.content_sha256.as_slice())
        .bind(factory_id.into_uuid())
        .execute(&mut *transaction)
        .await?;
        let row = sqlx::query(
            "SELECT id, name, version, definition, content_sha256
             FROM blueprint_versions
             WHERE factory_id = $1 AND name = $2 AND version = $3",
        )
        .bind(factory_id.into_uuid())
        .bind(&blueprint.name)
        .bind(&blueprint.version)
        .fetch_one(&mut *transaction)
        .await?;
        let digest: Vec<u8> = row.try_get("content_sha256")?;
        let record = BlueprintVersionRecord {
            id: BlueprintVersionId::from_uuid(row.try_get("id")?),
            name: row.try_get("name")?,
            version: row.try_get("version")?,
            definition: row.try_get("definition")?,
            content_sha256: digest.try_into().map_err(|_| StoreError::InvalidDigest)?,
        };
        if record.content_sha256 != blueprint.content_sha256 {
            return Err(StoreError::BlueprintVersionConflict);
        }
        transaction.commit().await?;
        Ok(record)
    }

    pub async fn load_blueprint_version(
        &self,
        blueprint_id: BlueprintVersionId,
    ) -> Result<BlueprintVersionRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "SELECT id, name, version, definition, content_sha256
             FROM blueprint_versions
             WHERE factory_id = $1 AND id = $2",
        )
        .bind(factory_id.into_uuid())
        .bind(blueprint_id.into_uuid())
        .fetch_one(&self.pool)
        .await?;
        let digest: Vec<u8> = row.try_get("content_sha256")?;

        Ok(BlueprintVersionRecord {
            id: BlueprintVersionId::from_uuid(row.try_get("id")?),
            name: row.try_get("name")?,
            version: row.try_get("version")?,
            definition: row.try_get("definition")?,
            content_sha256: digest.try_into().map_err(|_| StoreError::InvalidDigest)?,
        })
    }

    pub async fn list_pending_approvals(&self) -> Result<Vec<PendingApprovalRecord>, StoreError> {
        let factory_id = self.factory_id().await?;
        let rows = sqlx::query(
            "SELECT run_id, node_id, policy, action_sha256
             FROM approval_requests
             WHERE factory_id = $1 AND status = 'pending' AND expires_at > now()
             ORDER BY requested_at, id",
        )
        .bind(factory_id.into_uuid())
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|row| {
                let digest: Vec<u8> = row.try_get("action_sha256")?;
                Ok(PendingApprovalRecord {
                    run_id: RunId::from_uuid(row.try_get("run_id")?),
                    node_id: row.try_get("node_id")?,
                    policy: row.try_get("policy")?,
                    action_sha256: digest.try_into().map_err(|_| StoreError::InvalidDigest)?,
                })
            })
            .collect()
    }

    pub async fn list_waiting_pull_request_approval_gates(
        &self,
    ) -> Result<Vec<PullRequestApprovalGateRecord>, StoreError> {
        let factory_id = self.factory_id().await?;
        let rows = sqlx::query(
            "SELECT run_id, node_id, repository, pull_request_number, pull_request_url,
                    expected_head_sha, required_approvals, require_status_checks, allow_draft,
                    last_observation
             FROM pull_request_approval_gates
             WHERE factory_id = $1 AND status = 'waiting'
             ORDER BY created_at, run_id, node_id",
        )
        .bind(factory_id.into_uuid())
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|row| {
                Ok(PullRequestApprovalGateRecord {
                    run_id: RunId::from_uuid(row.try_get("run_id")?),
                    node_id: row.try_get("node_id")?,
                    repository: row.try_get("repository")?,
                    pull_request_number: row.try_get("pull_request_number")?,
                    pull_request_url: row.try_get("pull_request_url")?,
                    expected_head_sha: row.try_get("expected_head_sha")?,
                    required_approvals: row.try_get("required_approvals")?,
                    require_status_checks: row.try_get("require_status_checks")?,
                    allow_draft: row.try_get("allow_draft")?,
                    last_observation: row.try_get("last_observation")?,
                })
            })
            .collect()
    }

    pub async fn begin_pull_request_approval(
        &self,
        gate: &NewPullRequestApprovalGate,
    ) -> Result<RunRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;
        let inserted = sqlx::query(
            "INSERT INTO pull_request_approval_gates
                (run_id, node_id, repository, pull_request_number, pull_request_url,
                 expected_head_sha, required_approvals, require_status_checks, allow_draft,
                 factory_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
             ON CONFLICT (factory_id, run_id, node_id) DO NOTHING
             RETURNING run_id",
        )
        .bind(gate.run_id.into_uuid())
        .bind(&gate.node_id)
        .bind(&gate.repository)
        .bind(gate.pull_request_number)
        .bind(&gate.pull_request_url)
        .bind(&gate.expected_head_sha)
        .bind(gate.required_approvals)
        .bind(gate.require_status_checks)
        .bind(gate.allow_draft)
        .bind(factory_id.into_uuid())
        .fetch_optional(&mut *transaction)
        .await?;

        if inserted.is_none() {
            transaction.commit().await?;
            return self.load_run(gate.run_id).await;
        }

        let node_transition = sqlx::query(
            "UPDATE node_executions
             SET status = 'waiting_for_pull_request_approval', output = $4,
                 output_schema_sha256 = $5, updated_at = now()
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3 AND status = 'running'",
        )
        .bind(factory_id.into_uuid())
        .bind(gate.run_id.into_uuid())
        .bind(&gate.node_id)
        .bind(&gate.output)
        .bind(gate.output_schema_sha256.as_slice())
        .execute(&mut *transaction)
        .await?;
        if node_transition.rows_affected() != 1 {
            return Err(StoreError::PullRequestApprovalGateConflict);
        }

        let run_transition = sqlx::query(
            "UPDATE workflow_runs
             SET status = 'waiting_for_pull_request_approval', revision = revision + 1,
                 updated_at = now()
             WHERE factory_id = $1 AND id = $2 AND status = 'running'",
        )
        .bind(factory_id.into_uuid())
        .bind(gate.run_id.into_uuid())
        .execute(&mut *transaction)
        .await?;
        if run_transition.rows_affected() != 1 {
            return Err(StoreError::PullRequestApprovalGateConflict);
        }

        let sequence = allocate_event_sequence(&mut transaction, factory_id, gate.run_id).await?;
        insert_event(
            &mut transaction,
            factory_id,
            gate.run_id,
            sequence,
            "pull_request_approval.requested",
            &serde_json::json!({
                "node_id": gate.node_id,
                "repository": gate.repository,
                "pull_request_number": gate.pull_request_number,
                "pull_request_url": gate.pull_request_url,
                "expected_head_sha": gate.expected_head_sha,
                "required_approvals": gate.required_approvals,
                "require_status_checks": gate.require_status_checks,
                "allow_draft": gate.allow_draft,
            }),
        )
        .await?;
        transaction.commit().await?;
        self.load_run(gate.run_id).await
    }

    pub async fn record_pull_request_approval_observation(
        &self,
        run_id: RunId,
        node_id: &str,
        observation: &Value,
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "UPDATE pull_request_approval_gates
             SET last_observation = $4, updated_at = now()
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3 AND status = 'waiting'",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .bind(observation)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn satisfy_pull_request_approval(
        &self,
        run_id: RunId,
        node_id: &str,
        observation: &Value,
    ) -> Result<RunRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;
        let gate = sqlx::query(
            "UPDATE pull_request_approval_gates
             SET status = 'satisfied', last_observation = $4, satisfied_at = now(),
                 updated_at = now()
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3 AND status = 'waiting'
             RETURNING pull_request_url, expected_head_sha",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .bind(observation)
        .fetch_optional(&mut *transaction)
        .await?;

        if gate.is_none() {
            transaction.commit().await?;
            return self.load_run(run_id).await;
        }

        let node = sqlx::query(
            "UPDATE node_executions
             SET status = 'succeeded', updated_at = now()
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3
               AND status = 'waiting_for_pull_request_approval'
             RETURNING output, output_schema_sha256, runtime_sha256",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .fetch_one(&mut *transaction)
        .await?;

        let run_transition = sqlx::query(
            "UPDATE workflow_runs
             SET status = 'running', revision = revision + 1, updated_at = now()
             WHERE factory_id = $1 AND id = $2
               AND status = 'waiting_for_pull_request_approval'",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .execute(&mut *transaction)
        .await?;
        if run_transition.rows_affected() != 1 {
            return Err(StoreError::PullRequestApprovalGateConflict);
        }

        let sequence = allocate_event_sequence(&mut transaction, factory_id, run_id).await?;
        insert_event(
            &mut transaction,
            factory_id,
            run_id,
            sequence,
            "pull_request_approval.satisfied",
            &serde_json::json!({"node_id": node_id, "observation": observation}),
        )
        .await?;

        let output: Value = node.try_get("output")?;
        let output_schema_sha256: Option<Vec<u8>> = node.try_get("output_schema_sha256")?;
        let runtime_sha256: Option<Vec<u8>> = node.try_get("runtime_sha256")?;
        let sequence = allocate_event_sequence(&mut transaction, factory_id, run_id).await?;
        insert_event(
            &mut transaction,
            factory_id,
            run_id,
            sequence,
            "node.succeeded",
            &serde_json::json!({
                "node_id": node_id,
                "output": output,
                "output_schema_sha256": output_schema_sha256.map(hex_bytes),
                "runtime_sha256": runtime_sha256.map(hex_bytes),
            }),
        )
        .await?;

        transaction.commit().await?;
        self.load_run(run_id).await
    }

    pub async fn import_external_work_item(
        &self,
        item: &NewExternalWorkItem,
    ) -> Result<ExternalWorkItemRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO external_work_items
                (id, provider, repository, external_id, issue_number, title, body,
                 labels, source, run_id, factory_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
             ON CONFLICT (factory_id, provider, repository, external_id) DO NOTHING",
        )
        .bind(item.id)
        .bind(&item.provider)
        .bind(&item.repository)
        .bind(&item.external_id)
        .bind(item.issue_number)
        .bind(&item.title)
        .bind(&item.body)
        .bind(&item.labels)
        .bind(&item.source)
        .bind(item.run_id.into_uuid())
        .bind(factory_id.into_uuid())
        .execute(&mut *transaction)
        .await?;

        let row = sqlx::query(
            "SELECT id, provider, repository, external_id, issue_number, title, body,
                    labels, source, run_id, status_comment_sent
             FROM external_work_items
             WHERE factory_id = $1 AND provider = $2 AND repository = $3 AND external_id = $4",
        )
        .bind(factory_id.into_uuid())
        .bind(&item.provider)
        .bind(&item.repository)
        .bind(&item.external_id)
        .fetch_one(&mut *transaction)
        .await?;
        let record = decode_external_work_item(row)?;
        if record.run_id != item.run_id {
            return Err(StoreError::ExternalWorkItemConflict);
        }

        transaction.commit().await?;
        Ok(record)
    }

    pub async fn mark_external_comment_sent(
        &self,
        provider: &str,
        repository: &str,
        external_id: &str,
        run_id: RunId,
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        let result = sqlx::query(
            "UPDATE external_work_items
             SET status_comment_sent = true
             WHERE factory_id = $1 AND provider = $2 AND repository = $3
               AND external_id = $4 AND run_id = $5",
        )
        .bind(factory_id.into_uuid())
        .bind(provider)
        .bind(repository)
        .bind(external_id)
        .bind(run_id.into_uuid())
        .execute(&self.pool)
        .await?;

        if result.rows_affected() != 1 {
            return Err(StoreError::ExternalWorkItemConflict);
        }
        Ok(())
    }

    pub async fn load_external_work_item(
        &self,
        provider: &str,
        repository: &str,
        external_id: &str,
    ) -> Result<ExternalWorkItemRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "SELECT id, provider, repository, external_id, issue_number, title, body,
                    labels, source, run_id, status_comment_sent
             FROM external_work_items
             WHERE factory_id = $1 AND provider = $2 AND repository = $3 AND external_id = $4",
        )
        .bind(factory_id.into_uuid())
        .bind(provider)
        .bind(repository)
        .bind(external_id)
        .fetch_one(&self.pool)
        .await?;

        decode_external_work_item(row)
    }

    pub async fn plan_provider_operation(
        &self,
        run_id: RunId,
        node_id: &str,
        provider: &str,
        idempotency_key: &str,
        action_sha256: &[u8; 32],
        request: &Value,
    ) -> Result<ProviderOperationRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO provider_operations
                (id, run_id, node_id, provider, idempotency_key, action_sha256, request, factory_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (factory_id, provider, idempotency_key) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .bind(provider)
        .bind(idempotency_key)
        .bind(action_sha256.as_slice())
        .bind(request)
        .bind(factory_id.into_uuid())
        .execute(&mut *transaction)
        .await?;

        let row = sqlx::query(
            "SELECT id, run_id, node_id, provider, idempotency_key, action_sha256,
                    status, request, response
             FROM provider_operations
             WHERE factory_id = $1 AND provider = $2 AND idempotency_key = $3",
        )
        .bind(factory_id.into_uuid())
        .bind(provider)
        .bind(idempotency_key)
        .fetch_one(&mut *transaction)
        .await?;
        let operation = decode_provider_operation(row)?;
        if operation.run_id != run_id
            || operation.node_id != node_id
            || operation.action_sha256 != *action_sha256
        {
            return Err(StoreError::ProviderOperationConflict);
        }

        transaction.commit().await?;
        Ok(operation)
    }

    pub async fn complete_provider_operation(
        &self,
        provider: &str,
        idempotency_key: &str,
        action_sha256: &[u8; 32],
        response: &Value,
    ) -> Result<ProviderOperationRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "UPDATE provider_operations
             SET status = 'succeeded', response = $5, updated_at = now()
             WHERE factory_id = $1 AND provider = $2 AND idempotency_key = $3
               AND action_sha256 = $4
             RETURNING id, run_id, node_id, provider, idempotency_key, action_sha256,
                       status, request, response",
        )
        .bind(factory_id.into_uuid())
        .bind(provider)
        .bind(idempotency_key)
        .bind(action_sha256.as_slice())
        .bind(response)
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::ProviderOperationConflict)?;

        decode_provider_operation(row)
    }

    pub async fn create_run(&self, run: &NewRun) -> Result<RunRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;

        sqlx::query(
            "INSERT INTO workflow_runs
                (id, blueprint_version_id, status, input, input_sha256, revision, factory_id)
             VALUES ($1, $2, 'pending', $3, $4, 1, $5)",
        )
        .bind(run.id.into_uuid())
        .bind(run.blueprint_version_id.into_uuid())
        .bind(&run.input)
        .bind(run.input_sha256.as_slice())
        .bind(factory_id.into_uuid())
        .execute(&mut *transaction)
        .await?;

        sqlx::query(
            "INSERT INTO run_events (run_id, sequence, kind, payload, factory_id)
             VALUES ($1, 1, 'run.created', $2, $3)",
        )
        .bind(run.id.into_uuid())
        .bind(serde_json::json!({
            "blueprint_version_id": run.blueprint_version_id,
            "input_sha256": hex_digest(&run.input_sha256),
        }))
        .bind(factory_id.into_uuid())
        .execute(&mut *transaction)
        .await?;

        transaction.commit().await?;

        Ok(RunRecord {
            id: run.id,
            blueprint_version_id: run.blueprint_version_id,
            status: RunStatus::Pending,
            input: run.input.clone(),
            input_sha256: run.input_sha256,
            revision: 1,
        })
    }

    pub async fn ensure_run(&self, run: &NewRun) -> Result<RunRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;
        let inserted = sqlx::query(
            "INSERT INTO workflow_runs
                (id, blueprint_version_id, status, input, input_sha256, revision, factory_id)
             VALUES ($1, $2, 'pending', $3, $4, 1, $5)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(run.id.into_uuid())
        .bind(run.blueprint_version_id.into_uuid())
        .bind(&run.input)
        .bind(run.input_sha256.as_slice())
        .bind(factory_id.into_uuid())
        .execute(&mut *transaction)
        .await?
        .rows_affected()
            == 1;

        if inserted {
            sqlx::query(
                "INSERT INTO run_events (run_id, sequence, kind, payload, factory_id)
                 VALUES ($1, 1, 'run.created', $2, $3)",
            )
            .bind(run.id.into_uuid())
            .bind(serde_json::json!({
                "blueprint_version_id": run.blueprint_version_id,
                "input_sha256": hex_digest(&run.input_sha256),
            }))
            .bind(factory_id.into_uuid())
            .execute(&mut *transaction)
            .await?;
        }

        let row = sqlx::query(
            "SELECT id, blueprint_version_id, status, input, input_sha256, revision
             FROM workflow_runs WHERE factory_id = $1 AND id = $2",
        )
        .bind(factory_id.into_uuid())
        .bind(run.id.into_uuid())
        .fetch_one(&mut *transaction)
        .await?;
        let record = decode_run(row)?;
        if record.blueprint_version_id != run.blueprint_version_id
            || record.input_sha256 != run.input_sha256
        {
            return Err(StoreError::RunConflict);
        }
        transaction.commit().await?;
        Ok(record)
    }

    pub async fn list_active_runs(&self, limit: i64) -> Result<Vec<RunRecord>, StoreError> {
        let factory_id = self.factory_id().await?;
        let rows = sqlx::query(
            "SELECT id, blueprint_version_id, status, input, input_sha256, revision
             FROM workflow_runs
             WHERE factory_id = $1
               AND status IN ('pending', 'running', 'awaiting_approval', 'waiting_for_pull_request_approval')
             ORDER BY created_at, id
             LIMIT $2",
        )
        .bind(factory_id.into_uuid())
        .bind(limit.clamp(1, 100))
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(decode_run).collect()
    }

    pub async fn list_runs(&self, limit: i64) -> Result<Vec<RunRecord>, StoreError> {
        let factory_id = self.factory_id().await?;
        let rows = sqlx::query(
            "SELECT id, blueprint_version_id, status, input, input_sha256, revision
             FROM workflow_runs
             WHERE factory_id = $1
             ORDER BY created_at DESC, id DESC
             LIMIT $2",
        )
        .bind(factory_id.into_uuid())
        .bind(limit.clamp(1, 100))
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter().map(decode_run).collect()
    }

    pub async fn load_run(&self, run_id: RunId) -> Result<RunRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "SELECT id, blueprint_version_id, status, input, input_sha256, revision
             FROM workflow_runs
             WHERE factory_id = $1 AND id = $2",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .fetch_optional(&self.pool)
        .await?
        .ok_or(StoreError::RunNotFound(run_id))?;

        decode_run(row)
    }

    pub async fn load_events(&self, run_id: RunId) -> Result<Vec<RunEventRecord>, StoreError> {
        let factory_id = self.factory_id().await?;
        let rows = sqlx::query(
            "SELECT run_id, sequence, kind, payload
             FROM run_events
             WHERE factory_id = $1 AND run_id = $2
             ORDER BY sequence",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|row| {
                Ok(RunEventRecord {
                    run_id: RunId::from_uuid(row.try_get("run_id")?),
                    sequence: row.try_get("sequence")?,
                    kind: row.try_get("kind")?,
                    payload: row.try_get("payload")?,
                })
            })
            .collect()
    }

    pub async fn transition_run(
        &self,
        run_id: RunId,
        expected_revision: i64,
        from: RunStatus,
        to: RunStatus,
        event_kind: &str,
        event_payload: &Value,
    ) -> Result<RunRecord, StoreError> {
        if !from.can_transition_to(to) {
            return Err(StoreError::InvalidTransition { from, to });
        }

        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE workflow_runs
             SET status = $1,
                 revision = revision + 1,
                 next_event_sequence = next_event_sequence + 1,
                 updated_at = now()
             WHERE factory_id = $2 AND id = $3 AND revision = $4 AND status = $5
             RETURNING id, blueprint_version_id, status, input, input_sha256, revision,
                       next_event_sequence - 1 AS event_sequence",
        )
        .bind(to.as_str())
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .bind(expected_revision)
        .bind(from.as_str())
        .fetch_optional(&mut *transaction)
        .await?;

        let Some(updated) = updated else {
            let actual =
                sqlx::query("SELECT revision FROM workflow_runs WHERE factory_id = $1 AND id = $2")
                    .bind(factory_id.into_uuid())
                    .bind(run_id.into_uuid())
                    .fetch_optional(&mut *transaction)
                    .await?;

            return match actual {
                Some(row) => Err(StoreError::StaleRevision {
                    expected: expected_revision,
                    actual: row.try_get("revision")?,
                }),
                None => Err(StoreError::RunNotFound(run_id)),
            };
        };

        let event_sequence: i64 = updated.try_get("event_sequence")?;
        let record = decode_run(updated)?;
        sqlx::query(
            "INSERT INTO run_events (run_id, sequence, kind, payload, factory_id)
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(run_id.into_uuid())
        .bind(event_sequence)
        .bind(event_kind)
        .bind(event_payload)
        .bind(factory_id.into_uuid())
        .execute(&mut *transaction)
        .await?;

        transaction.commit().await?;
        Ok(record)
    }

    pub async fn initialize_nodes(
        &self,
        run_id: RunId,
        node_ids: &[String],
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;
        for node_id in node_ids {
            sqlx::query(
                "INSERT INTO node_executions (run_id, node_id, factory_id)
                 SELECT $1, $2, $3
                 WHERE EXISTS (SELECT 1 FROM workflow_runs
                               WHERE factory_id = $3 AND id = $1)
                 ON CONFLICT (factory_id, run_id, node_id) DO NOTHING",
            )
            .bind(run_id.into_uuid())
            .bind(node_id)
            .bind(factory_id.into_uuid())
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    pub async fn load_node_executions(
        &self,
        run_id: RunId,
    ) -> Result<Vec<NodeExecutionRecord>, StoreError> {
        let factory_id = self.factory_id().await?;
        let rows = sqlx::query(
            "SELECT run_id, node_id, status, attempt, output, output_schema_sha256, runtime_sha256
             FROM node_executions
             WHERE factory_id = $1 AND run_id = $2
             ORDER BY node_id",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter().map(decode_node).collect()
    }

    pub async fn claim_node(
        &self,
        run_id: RunId,
        node_id: &str,
    ) -> Result<NodeExecutionRecord, StoreError> {
        self.claim_node_inner(run_id, node_id, true).await
    }

    /// Candidate jobs are not implicitly retried after an interrupted claim.
    pub async fn claim_candidate_test(
        &self,
        run_id: RunId,
        node_id: &str,
    ) -> Result<NodeExecutionRecord, StoreError> {
        self.claim_node_inner(run_id, node_id, false).await
    }

    async fn claim_node_inner(
        &self,
        run_id: RunId,
        node_id: &str,
        allow_running: bool,
    ) -> Result<NodeExecutionRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE node_executions
             SET status = 'running', attempt = attempt + 1, updated_at = now()
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3 AND status = 'pending'
             RETURNING run_id, node_id, status, attempt, output, output_schema_sha256, runtime_sha256",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .fetch_optional(&mut *transaction)
        .await?;

        let Some(updated) = updated else {
            let existing =
                load_node_in_transaction(&mut transaction, factory_id, run_id, node_id).await?;
            if allow_running && existing.status == NodeExecutionStatus::Running {
                transaction.commit().await?;
                return Ok(existing);
            }
            return Err(StoreError::NodeStateConflict {
                node_id: node_id.to_owned(),
                status: existing.status,
            });
        };

        let record = decode_node(updated)?;
        let sequence = allocate_event_sequence(&mut transaction, factory_id, run_id).await?;
        insert_event(
            &mut transaction,
            factory_id,
            run_id,
            sequence,
            "node.started",
            &serde_json::json!({"node_id": node_id, "attempt": record.attempt}),
        )
        .await?;
        transaction.commit().await?;
        Ok(record)
    }

    /// Only for the exact-candidate worker after private publication and PR readback.
    pub async fn complete_candidate_evidence(
        &self,
        run_id: RunId,
        node_id: &str,
        output: &Value,
        schema: &[u8; 32],
        publication: &CandidateEvidencePublication,
    ) -> Result<NodeExecutionRecord, StoreError> {
        self.complete_node_inner(
            run_id,
            node_id,
            output,
            Some(schema),
            None,
            None,
            Some(publication),
        )
        .await
    }

    pub async fn complete_node(
        &self,
        run_id: RunId,
        node_id: &str,
        output: &Value,
    ) -> Result<NodeExecutionRecord, StoreError> {
        self.complete_node_with_metadata(run_id, node_id, output, None, None)
            .await
    }

    pub async fn complete_node_with_metadata(
        &self,
        run_id: RunId,
        node_id: &str,
        output: &Value,
        output_schema_sha256: Option<&[u8; 32]>,
        runtime_sha256: Option<&[u8; 32]>,
    ) -> Result<NodeExecutionRecord, StoreError> {
        self.complete_node_inner(
            run_id,
            node_id,
            output,
            output_schema_sha256,
            runtime_sha256,
            None,
            None,
        )
        .await
    }

    /// Called only with a scheduler-generated receipt after verified test success.
    pub async fn complete_candidate_test(
        &self,
        run_id: RunId,
        node_id: &str,
        output: &Value,
        schema: &[u8; 32],
        runtime: &[u8; 32],
        receipt: &Value,
    ) -> Result<NodeExecutionRecord, StoreError> {
        self.complete_node_inner(
            run_id,
            node_id,
            output,
            Some(schema),
            Some(runtime),
            Some(receipt),
            None,
        )
        .await
    }

    /// Reserve a candidate producer or test intake once. A later authorization cannot retarget it.
    pub async fn reserve_candidate_test_intake(
        &self,
        run_id: RunId,
        node_id: &str,
        intake: &[u8; 32],
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        // Both the primary key and the factory-scoped key arbitrate concurrent
        // inserts. The scoped verification below still requires the pinned digest.
        sqlx::query(
            "INSERT INTO candidate_test_intakes (run_id, node_id, intake_sha256, factory_id)
             SELECT run_id, node_id, $4, factory_id FROM node_executions
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3 AND status = 'pending'
             ON CONFLICT DO NOTHING",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .bind(intake.as_slice())
        .execute(&self.pool)
        .await?;
        self.verify_candidate_test_intake(run_id, node_id, intake)
            .await
    }

    pub async fn verify_candidate_test_intake(
        &self,
        run_id: RunId,
        node_id: &str,
        intake: &[u8; 32],
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        let stored: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT intake_sha256 FROM candidate_test_intakes
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .fetch_optional(&self.pool)
        .await?;
        if stored.as_deref() != Some(intake.as_slice()) {
            return Err(StoreError::CandidateTestIntakeConflict);
        }
        Ok(())
    }

    pub async fn load_candidate_test_receipt(
        &self,
        run_id: RunId,
        node_id: &str,
    ) -> Result<Option<Value>, StoreError> {
        let factory_id = self.factory_id().await?;
        Ok(sqlx::query_scalar(
            "SELECT receipt FROM candidate_test_receipts
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .fetch_optional(&self.pool)
        .await?)
    }

    #[allow(clippy::too_many_arguments)]
    async fn complete_node_inner(
        &self,
        run_id: RunId,
        node_id: &str,
        output: &Value,
        output_schema_sha256: Option<&[u8; 32]>,
        runtime_sha256: Option<&[u8; 32]>,
        candidate_receipt: Option<&Value>,
        publication: Option<&CandidateEvidencePublication>,
    ) -> Result<NodeExecutionRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;
        let updated = sqlx::query(
            "UPDATE node_executions
             SET status = 'succeeded', output = $4, output_schema_sha256 = $5,
                 runtime_sha256 = $6, updated_at = now()
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3 AND status = 'running'
             RETURNING run_id, node_id, status, attempt, output, output_schema_sha256, runtime_sha256",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .bind(output)
        .bind(output_schema_sha256.map(|digest| digest.as_slice()))
        .bind(runtime_sha256.map(|digest| digest.as_slice()))
        .fetch_optional(&mut *transaction)
        .await?;

        let Some(updated) = updated else {
            let existing =
                load_node_in_transaction(&mut transaction, factory_id, run_id, node_id).await?;
            if candidate_receipt.is_none()
                && publication.is_none()
                && existing.status == NodeExecutionStatus::Succeeded
            {
                transaction.commit().await?;
                return Ok(existing);
            }
            return Err(StoreError::NodeStateConflict {
                node_id: node_id.to_owned(),
                status: existing.status,
            });
        };

        if let Some(receipt) = candidate_receipt {
            sqlx::query("INSERT INTO candidate_test_receipts (run_id, node_id, receipt, factory_id) VALUES ($1, $2, $3, $4)")
                .bind(run_id.into_uuid())
                .bind(node_id)
                .bind(receipt)
                .bind(factory_id.into_uuid())
                .execute(&mut *transaction)
                .await?;
        }

        if let Some(publication) = publication {
            sqlx::query(
                "INSERT INTO candidate_evidence_publications
                 (run_id, node_id, repository, pull_request_number, head_sha, action_sha256, record_sha256, factory_id)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(run_id.into_uuid())
            .bind(node_id)
            .bind(&publication.repository)
            .bind(publication.pull_request_number)
            .bind(&publication.head_sha)
            .bind(publication.action_sha256.as_slice())
            .bind(publication.record_sha256.as_slice())
            .bind(factory_id.into_uuid())
            .execute(&mut *transaction)
            .await?;
        }

        let record = decode_node(updated)?;
        let sequence = allocate_event_sequence(&mut transaction, factory_id, run_id).await?;
        insert_event(
            &mut transaction,
            factory_id,
            run_id,
            sequence,
            "node.succeeded",
            &serde_json::json!({
                "node_id": node_id,
                "output": output,
                "output_schema_sha256": output_schema_sha256.map(hex_digest),
                "runtime_sha256": runtime_sha256.map(hex_digest),
            }),
        )
        .await?;
        transaction.commit().await?;
        Ok(record)
    }

    pub async fn fail_node(
        &self,
        run_id: RunId,
        node_id: &str,
        error: &str,
    ) -> Result<RunRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;
        sqlx::query(
            "UPDATE node_executions SET status = 'failed', updated_at = now()
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3
               AND status IN ('pending', 'running')",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            "UPDATE workflow_runs SET status = 'failed', revision = revision + 1, updated_at = now()
             WHERE factory_id = $1 AND id = $2 AND status IN ('pending', 'running')",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .execute(&mut *transaction)
        .await?;
        let sequence = allocate_event_sequence(&mut transaction, factory_id, run_id).await?;
        insert_event(
            &mut transaction,
            factory_id,
            run_id,
            sequence,
            "node.failed",
            &serde_json::json!({"node_id": node_id, "error": error}),
        )
        .await?;
        transaction.commit().await?;
        self.load_run(run_id).await
    }

    pub async fn request_node_approval(
        &self,
        run_id: RunId,
        node_id: &str,
        policy: &str,
        action_sha256: &[u8; 32],
    ) -> Result<RunRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;

        sqlx::query(
            "UPDATE node_executions
             SET status = 'awaiting_approval', updated_at = now()
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3 AND status = 'pending'",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .execute(&mut *transaction)
        .await?;

        sqlx::query(
            "UPDATE workflow_runs
             SET status = 'awaiting_approval', revision = revision + 1, updated_at = now()
             WHERE factory_id = $1 AND id = $2 AND status = 'running'",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .execute(&mut *transaction)
        .await?;

        sqlx::query(
            "INSERT INTO approval_requests
                (id, run_id, node_id, policy, action_sha256, expires_at, factory_id)
             VALUES ($1, $2, $3, $4, $5, now() + interval '24 hours', $6)",
        )
        .bind(Uuid::now_v7())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .bind(policy)
        .bind(action_sha256.as_slice())
        .bind(factory_id.into_uuid())
        .execute(&mut *transaction)
        .await?;

        let sequence = allocate_event_sequence(&mut transaction, factory_id, run_id).await?;
        insert_event(
            &mut transaction,
            factory_id,
            run_id,
            sequence,
            "approval.requested",
            &serde_json::json!({
                "node_id": node_id,
                "policy": policy,
                "action_sha256": hex_digest(action_sha256),
            }),
        )
        .await?;

        transaction.commit().await?;
        self.load_run(run_id).await
    }

    /// Read the durable human decision for a running, manually gated action.
    /// A pending, late, rejected, or differently scoped decision is not authority.
    pub async fn approved_running_node_digest(
        &self,
        run_id: RunId,
        node_id: &str,
        policy: &str,
    ) -> Result<[u8; 32], StoreError> {
        let factory_id = self.factory_id().await?;
        let digest: Option<Vec<u8>> = sqlx::query_scalar(
            "SELECT a.action_sha256 FROM approval_requests a
             JOIN node_executions n
               ON (n.factory_id, n.run_id, n.node_id) = (a.factory_id, a.run_id, a.node_id)
             JOIN workflow_runs r
               ON (r.factory_id, r.id) = (a.factory_id, a.run_id)
             WHERE a.factory_id = $1 AND a.run_id = $2 AND a.node_id = $3 AND a.policy = $4
               AND a.status = 'approved' AND a.decided_at <= a.expires_at
               AND length(trim(a.decided_by)) > 0
               AND n.status = 'running' AND r.status = 'running'",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .bind(policy)
        .fetch_optional(&self.pool)
        .await?;
        digest
            .and_then(|digest| digest.try_into().ok())
            .ok_or(StoreError::ApprovalMismatch)
    }

    /// Exact unexpired manual request on an awaiting Run/node.
    pub async fn pending_manual_request_id(
        &self,
        run: RunId,
        node: &str,
        digest: &[u8; 32],
    ) -> Result<Option<Uuid>, StoreError> {
        let factory_id = self.factory_id().await?;
        Ok(sqlx::query_scalar(
            "SELECT a.id FROM approval_requests a
             JOIN node_executions n
               ON (n.factory_id, n.run_id, n.node_id) = (a.factory_id, a.run_id, a.node_id)
             JOIN workflow_runs r
               ON (r.factory_id, r.id) = (a.factory_id, a.run_id)
             WHERE a.factory_id = $1 AND a.run_id = $2 AND a.node_id = $3 AND a.action_sha256 = $4
               AND a.policy = 'manual' AND a.status = 'pending'
               AND a.expires_at > clock_timestamp()
               AND r.status = 'awaiting_approval' AND n.status = 'awaiting_approval'",
        )
        .bind(factory_id.into_uuid())
        .bind(run.into_uuid())
        .bind(node)
        .bind(digest.as_slice())
        .fetch_optional(&self.pool)
        .await?)
    }

    pub async fn decide_inspected_manual_request(
        &self,
        run: RunId,
        node: &str,
        digest: &[u8; 32],
        request: Uuid,
        actor: &str,
        approve: bool,
    ) -> Result<RunRecord, StoreError> {
        if approve {
            self.approve_node_inner(run, node, digest, actor, Some(request))
                .await
        } else {
            self.reject_node_inner(run, node, digest, actor, Some(request))
                .await
        }
    }

    pub async fn approve_node(
        &self,
        run_id: RunId,
        node_id: &str,
        expected_action_sha256: &[u8; 32],
        decided_by: &str,
    ) -> Result<RunRecord, StoreError> {
        self.approve_node_inner(run_id, node_id, expected_action_sha256, decided_by, None)
            .await
    }

    async fn approve_node_inner(
        &self,
        run_id: RunId,
        node_id: &str,
        expected_action_sha256: &[u8; 32],
        decided_by: &str,
        request: Option<Uuid>,
    ) -> Result<RunRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;

        let approval = sqlx::query(
            "UPDATE approval_requests
             SET status = 'approved', decided_at = now(), decided_by = $5
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3 AND status = 'pending'
               AND action_sha256 = $4
               AND ($6::uuid IS NULL OR (
                   id = $6 AND policy = 'manual' AND expires_at > clock_timestamp()
                   AND EXISTS (SELECT 1 FROM node_executions
                               WHERE factory_id = $1 AND run_id = $2 AND node_id = $3
                                 AND status = 'awaiting_approval')
                   AND EXISTS (SELECT 1 FROM workflow_runs
                               WHERE factory_id = $1 AND id = $2
                                 AND status = 'awaiting_approval')))
             RETURNING id",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .bind(expected_action_sha256.as_slice())
        .bind(decided_by)
        .bind(request)
        .fetch_optional(&mut *transaction)
        .await?;
        if approval.is_none() {
            return Err(StoreError::ApprovalMismatch);
        }

        sqlx::query(
            "UPDATE node_executions
             SET status = 'running', attempt = attempt + 1, updated_at = now()
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3
               AND status = 'awaiting_approval'",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .execute(&mut *transaction)
        .await?;

        sqlx::query(
            "UPDATE workflow_runs
             SET status = 'running', revision = revision + 1, updated_at = now()
             WHERE factory_id = $1 AND id = $2 AND status = 'awaiting_approval'",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .execute(&mut *transaction)
        .await?;

        let sequence = allocate_event_sequence(&mut transaction, factory_id, run_id).await?;
        insert_event(
            &mut transaction,
            factory_id,
            run_id,
            sequence,
            "approval.approved",
            &serde_json::json!({"node_id": node_id, "decided_by": decided_by}),
        )
        .await?;

        let started_sequence =
            allocate_event_sequence(&mut transaction, factory_id, run_id).await?;
        insert_event(
            &mut transaction,
            factory_id,
            run_id,
            started_sequence,
            "node.started",
            &serde_json::json!({"node_id": node_id, "attempt": 1}),
        )
        .await?;

        transaction.commit().await?;
        self.load_run(run_id).await
    }

    pub async fn reject_node(
        &self,
        run_id: RunId,
        node_id: &str,
        expected_action_sha256: &[u8; 32],
        decided_by: &str,
    ) -> Result<RunRecord, StoreError> {
        self.reject_node_inner(run_id, node_id, expected_action_sha256, decided_by, None)
            .await
    }

    async fn reject_node_inner(
        &self,
        run_id: RunId,
        node_id: &str,
        expected_action_sha256: &[u8; 32],
        decided_by: &str,
        request: Option<Uuid>,
    ) -> Result<RunRecord, StoreError> {
        let factory_id = self.factory_id().await?;
        let mut transaction = self.pool.begin().await?;

        let approval = sqlx::query(
            "UPDATE approval_requests
             SET status = 'rejected', decided_at = now(), decided_by = $5
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3 AND status = 'pending'
               AND action_sha256 = $4
               AND ($6::uuid IS NULL OR (
                   id = $6 AND policy = 'manual' AND expires_at > clock_timestamp()
                   AND EXISTS (SELECT 1 FROM node_executions
                               WHERE factory_id = $1 AND run_id = $2 AND node_id = $3
                                 AND status = 'awaiting_approval')
                   AND EXISTS (SELECT 1 FROM workflow_runs
                               WHERE factory_id = $1 AND id = $2
                                 AND status = 'awaiting_approval')))
             RETURNING id",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .bind(expected_action_sha256.as_slice())
        .bind(decided_by)
        .bind(request)
        .fetch_optional(&mut *transaction)
        .await?;
        if approval.is_none() {
            return Err(StoreError::ApprovalMismatch);
        }

        sqlx::query(
            "UPDATE node_executions
             SET status = 'failed', updated_at = now()
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3
               AND status = 'awaiting_approval'",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .execute(&mut *transaction)
        .await?;

        sqlx::query(
            "UPDATE workflow_runs
             SET status = 'failed', revision = revision + 1, updated_at = now()
             WHERE factory_id = $1 AND id = $2 AND status = 'awaiting_approval'",
        )
        .bind(factory_id.into_uuid())
        .bind(run_id.into_uuid())
        .execute(&mut *transaction)
        .await?;

        let sequence = allocate_event_sequence(&mut transaction, factory_id, run_id).await?;
        insert_event(
            &mut transaction,
            factory_id,
            run_id,
            sequence,
            "approval.rejected",
            &serde_json::json!({"node_id": node_id, "decided_by": decided_by}),
        )
        .await?;

        transaction.commit().await?;
        self.load_run(run_id).await
    }

    pub async fn create_github_setup_state(
        &self,
        state_sha256: &[u8; 32],
        origin: &str,
        lifetime_seconds: i32,
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "INSERT INTO github_app_setup_states (state_sha256, origin, expires_at, factory_id)
             VALUES ($1, $2, now() + make_interval(secs => $3), $4)",
        )
        .bind(state_sha256.as_slice())
        .bind(origin)
        .bind(lifetime_seconds)
        .bind(factory_id.into_uuid())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn consume_github_setup_state(
        &self,
        state_sha256: &[u8; 32],
    ) -> Result<Option<String>, StoreError> {
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "UPDATE github_app_setup_states
             SET consumed_at = now()
             WHERE factory_id = $1 AND state_sha256 = $2
               AND consumed_at IS NULL AND expires_at > now()
             RETURNING origin",
        )
        .bind(factory_id.into_uuid())
        .bind(state_sha256.as_slice())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|row| row.get("origin")))
    }

    pub async fn save_github_app_connection(
        &self,
        app_id: i64,
        app_slug: &str,
        pem_sha256: &[u8; 32],
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "INSERT INTO github_app_connections
                (singleton, app_id, app_slug, installation_id, repositories, pem_sha256, factory_id)
             VALUES (true, $1, $2, NULL, '[]'::jsonb, $3, $4)
             ON CONFLICT (factory_id, singleton) DO UPDATE SET
                app_id = EXCLUDED.app_id,
                app_slug = EXCLUDED.app_slug,
                installation_id = NULL,
                repositories = '[]'::jsonb,
                pem_sha256 = EXCLUDED.pem_sha256,
                updated_at = now()",
        )
        .bind(app_id)
        .bind(app_slug)
        .bind(pem_sha256.as_slice())
        .bind(factory_id.into_uuid())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn load_github_app_connection(
        &self,
    ) -> Result<Option<GithubAppConnectionRecord>, StoreError> {
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "SELECT app_id, app_slug, installation_id, repositories, pem_sha256
             FROM github_app_connections WHERE factory_id = $1 AND singleton = true",
        )
        .bind(factory_id.into_uuid())
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            let repositories: Value = row.try_get("repositories")?;
            let repositories = serde_json::from_value(repositories)
                .map_err(|_| StoreError::InvalidGithubConnection)?;
            let digest: Vec<u8> = row.try_get("pem_sha256")?;
            Ok(GithubAppConnectionRecord {
                app_id: row.try_get("app_id")?,
                app_slug: row.try_get("app_slug")?,
                installation_id: row.try_get("installation_id")?,
                repositories,
                pem_sha256: digest.try_into().map_err(|_| StoreError::InvalidDigest)?,
            })
        })
        .transpose()
    }

    pub async fn set_github_installation(&self, installation_id: i64) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "UPDATE github_app_connections
             SET installation_id = $2, repositories = '[]'::jsonb, updated_at = now()
             WHERE factory_id = $1 AND singleton = true",
        )
        .bind(factory_id.into_uuid())
        .bind(installation_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn set_github_repositories(&self, repositories: &[String]) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "UPDATE github_app_connections
             SET repositories = $2, updated_at = now()
             WHERE factory_id = $1 AND singleton = true",
        )
        .bind(factory_id.into_uuid())
        .bind(serde_json::to_value(repositories).map_err(|_| StoreError::InvalidGithubConnection)?)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn delete_github_app_connection(&self) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "DELETE FROM github_app_connections WHERE factory_id = $1 AND singleton = true",
        )
        .bind(factory_id.into_uuid())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn create_github_workflow_source_setup_state(
        &self,
        state_sha256: &[u8; 32],
        origin: &str,
        role: GithubAppRole,
        lifetime_seconds: i32,
    ) -> Result<(), StoreError> {
        if role != GithubAppRole::WorkflowSource {
            return Err(StoreError::GithubAppRoleMismatch);
        }
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "INSERT INTO github_workflow_source_app_setup_states
                (factory_id, role, state_sha256, origin, expires_at)
             VALUES ($1, $2, $3, $4, now() + make_interval(secs => $5))",
        )
        .bind(factory_id.into_uuid())
        .bind(role.as_str())
        .bind(state_sha256.as_slice())
        .bind(origin)
        .bind(lifetime_seconds)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn consume_github_workflow_source_setup_state(
        &self,
        state_sha256: &[u8; 32],
        role: GithubAppRole,
    ) -> Result<Option<String>, StoreError> {
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "UPDATE github_workflow_source_app_setup_states
             SET consumed_at = now()
             WHERE factory_id = $1 AND role = $2 AND state_sha256 = $3
               AND consumed_at IS NULL AND expires_at > now()
             RETURNING origin",
        )
        .bind(factory_id.into_uuid())
        .bind(role.as_str())
        .bind(state_sha256.as_slice())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|row| row.get("origin")))
    }

    pub async fn save_github_workflow_source_app_connection(
        &self,
        connection: &GithubWorkflowSourceAppConnectionRecord,
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "INSERT INTO github_workflow_source_app_connections
                (factory_id, role, singleton, app_id, app_slug, installation_id,
                 repositories, pem_sha256)
             VALUES ($1, 'workflow-source', true, $2, $3, $4, $5, $6)
             ON CONFLICT (factory_id, singleton) DO UPDATE SET
                app_id = EXCLUDED.app_id,
                app_slug = EXCLUDED.app_slug,
                installation_id = EXCLUDED.installation_id,
                repositories = EXCLUDED.repositories,
                pem_sha256 = EXCLUDED.pem_sha256,
                updated_at = now()",
        )
        .bind(factory_id.into_uuid())
        .bind(connection.app_id)
        .bind(&connection.app_slug)
        .bind(connection.installation_id)
        .bind(
            serde_json::to_value(&connection.repositories)
                .map_err(|_| StoreError::InvalidGithubConnection)?,
        )
        .bind(connection.pem_sha256.as_slice())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn load_github_workflow_source_app_connection(
        &self,
    ) -> Result<Option<GithubWorkflowSourceAppConnectionRecord>, StoreError> {
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "SELECT app_id, app_slug, installation_id, repositories, pem_sha256
             FROM github_workflow_source_app_connections
             WHERE factory_id = $1 AND role = 'workflow-source' AND singleton = true",
        )
        .bind(factory_id.into_uuid())
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            let repositories: Value = row.try_get("repositories")?;
            let repositories = serde_json::from_value(repositories)
                .map_err(|_| StoreError::InvalidGithubConnection)?;
            let digest: Vec<u8> = row.try_get("pem_sha256")?;
            Ok(GithubWorkflowSourceAppConnectionRecord {
                app_id: row.try_get("app_id")?,
                app_slug: row.try_get("app_slug")?,
                installation_id: row.try_get("installation_id")?,
                repositories,
                pem_sha256: digest.try_into().map_err(|_| StoreError::InvalidDigest)?,
            })
        })
        .transpose()
    }

    pub async fn set_github_workflow_source_installation(
        &self,
        expected_app_id: i64,
        expected_pem_sha256: &[u8; 32],
        installation_id: i64,
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        let result = sqlx::query(
            "UPDATE github_workflow_source_app_connections
             SET installation_id = $2,
                 repositories = CASE
                     WHEN installation_id IS DISTINCT FROM $2 THEN '[]'::jsonb
                     ELSE repositories
                 END,
                 updated_at = now()
             WHERE factory_id = $1 AND role = 'workflow-source' AND singleton = true
               AND app_id = $3 AND pem_sha256 = $4",
        )
        .bind(factory_id.into_uuid())
        .bind(installation_id)
        .bind(expected_app_id)
        .bind(expected_pem_sha256.as_slice())
        .execute(&self.pool)
        .await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::InvalidGithubConnection);
        }
        Ok(())
    }

    pub async fn set_github_workflow_source_repositories(
        &self,
        expected_app_id: i64,
        expected_pem_sha256: &[u8; 32],
        expected_installation_id: i64,
        repositories: &[String],
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        let result = sqlx::query(
            "UPDATE github_workflow_source_app_connections
             SET repositories = $2, updated_at = now()
             WHERE factory_id = $1 AND role = 'workflow-source' AND singleton = true
               AND app_id = $3 AND pem_sha256 = $4 AND installation_id = $5",
        )
        .bind(factory_id.into_uuid())
        .bind(serde_json::to_value(repositories).map_err(|_| StoreError::InvalidGithubConnection)?)
        .bind(expected_app_id)
        .bind(expected_pem_sha256.as_slice())
        .bind(expected_installation_id)
        .execute(&self.pool)
        .await?;
        if result.rows_affected() != 1 {
            return Err(StoreError::InvalidGithubConnection);
        }
        Ok(())
    }

    pub async fn delete_github_workflow_source_app_connection(&self) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "DELETE FROM github_workflow_source_app_connections
             WHERE factory_id = $1 AND singleton = true",
        )
        .bind(factory_id.into_uuid())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn create_github_merge_setup_state(
        &self,
        state_sha256: &[u8; 32],
        origin: &str,
        lifetime_seconds: i32,
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "INSERT INTO github_merge_app_setup_states (state_sha256, origin, expires_at, factory_id)
             VALUES ($1, $2, now() + make_interval(secs => $3), $4)",
        )
        .bind(state_sha256.as_slice())
        .bind(origin)
        .bind(lifetime_seconds)
        .bind(factory_id.into_uuid())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn consume_github_merge_setup_state(
        &self,
        state_sha256: &[u8; 32],
    ) -> Result<Option<String>, StoreError> {
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "UPDATE github_merge_app_setup_states SET consumed_at = now()
             WHERE factory_id = $1 AND state_sha256 = $2
               AND consumed_at IS NULL AND expires_at > now()
             RETURNING origin",
        )
        .bind(factory_id.into_uuid())
        .bind(state_sha256.as_slice())
        .fetch_optional(&self.pool)
        .await?;
        Ok(row.map(|row| row.get("origin")))
    }

    pub async fn save_github_merge_app_candidate(
        &self,
        candidate: &GithubMergeAppCandidateRecord,
        lifetime_seconds: i32,
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "INSERT INTO github_merge_app_candidates
                (singleton, app_id, app_slug, installation_id, pem_sha256,
                 secret_suffix, expires_at, factory_id)
             VALUES (true, $1, $2, $3, $4, $5,
                     now() + make_interval(secs => $6), $7)
             ON CONFLICT (factory_id, singleton) DO UPDATE SET
                app_id=EXCLUDED.app_id, app_slug=EXCLUDED.app_slug,
                installation_id=EXCLUDED.installation_id,
                pem_sha256=EXCLUDED.pem_sha256,
                secret_suffix=EXCLUDED.secret_suffix,
                expires_at=EXCLUDED.expires_at, updated_at=now()",
        )
        .bind(candidate.app_id)
        .bind(&candidate.app_slug)
        .bind(candidate.installation_id)
        .bind(candidate.pem_sha256.as_slice())
        .bind(&candidate.secret_suffix)
        .bind(lifetime_seconds)
        .bind(factory_id.into_uuid())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn load_github_merge_app_candidate(
        &self,
    ) -> Result<Option<GithubMergeAppCandidateRecord>, StoreError> {
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "SELECT app_id, app_slug, installation_id, pem_sha256, secret_suffix
             FROM github_merge_app_candidates
             WHERE factory_id = $1 AND singleton=true AND expires_at > now()",
        )
        .bind(factory_id.into_uuid())
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            let digest: Vec<u8> = row.try_get("pem_sha256")?;
            Ok(GithubMergeAppCandidateRecord {
                app_id: row.try_get("app_id")?,
                app_slug: row.try_get("app_slug")?,
                installation_id: row.try_get("installation_id")?,
                pem_sha256: digest.try_into().map_err(|_| StoreError::InvalidDigest)?,
                secret_suffix: row.try_get("secret_suffix")?,
            })
        })
        .transpose()
    }

    pub async fn set_github_merge_candidate_installation(
        &self,
        installation_id: i64,
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "UPDATE github_merge_app_candidates
             SET installation_id=$2, updated_at=now()
             WHERE factory_id = $1 AND singleton=true AND expires_at > now()",
        )
        .bind(factory_id.into_uuid())
        .bind(installation_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn delete_github_merge_app_candidate(&self) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "DELETE FROM github_merge_app_candidates WHERE factory_id = $1 AND singleton=true",
        )
        .bind(factory_id.into_uuid())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn save_github_merge_app_connection(
        &self,
        connection: &GithubMergeAppConnectionRecord,
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "INSERT INTO github_merge_app_connections
                (singleton, app_id, app_slug, installation_id, repositories,
                 provider_subject, pem_sha256, factory_id)
             VALUES (true, $1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (factory_id, singleton) DO UPDATE SET
                app_id = EXCLUDED.app_id,
                app_slug = EXCLUDED.app_slug,
                installation_id = EXCLUDED.installation_id,
                repositories = EXCLUDED.repositories,
                provider_subject = EXCLUDED.provider_subject,
                pem_sha256 = EXCLUDED.pem_sha256,
                updated_at = now()",
        )
        .bind(connection.app_id)
        .bind(&connection.app_slug)
        .bind(connection.installation_id)
        .bind(
            serde_json::to_value(&connection.repositories)
                .map_err(|_| StoreError::InvalidGithubConnection)?,
        )
        .bind(&connection.provider_subject)
        .bind(connection.pem_sha256.as_slice())
        .bind(factory_id.into_uuid())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn load_github_merge_app_connection(
        &self,
    ) -> Result<Option<GithubMergeAppConnectionRecord>, StoreError> {
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "SELECT app_id, app_slug, installation_id, repositories,
                    provider_subject, pem_sha256
             FROM github_merge_app_connections WHERE factory_id = $1 AND singleton = true",
        )
        .bind(factory_id.into_uuid())
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            let repositories: Value = row.try_get("repositories")?;
            let repositories = serde_json::from_value(repositories)
                .map_err(|_| StoreError::InvalidGithubConnection)?;
            let digest: Vec<u8> = row.try_get("pem_sha256")?;
            Ok(GithubMergeAppConnectionRecord {
                app_id: row.try_get("app_id")?,
                app_slug: row.try_get("app_slug")?,
                installation_id: row.try_get("installation_id")?,
                repositories,
                provider_subject: row.try_get("provider_subject")?,
                pem_sha256: digest.try_into().map_err(|_| StoreError::InvalidDigest)?,
            })
        })
        .transpose()
    }

    pub async fn delete_github_merge_app_connection(&self) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "DELETE FROM github_merge_app_connections WHERE factory_id = $1 AND singleton = true",
        )
        .bind(factory_id.into_uuid())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn save_automation_settings(
        &self,
        settings: &AutomationSettingsRecord,
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "INSERT INTO automation_settings
                (singleton, target_repository, workflow_repository, workflow_path, workflow_ref,
                 approval_connection_id, approval_guild_id, approval_channel_id,
                 approval_thread_id, factory_id)
             VALUES (true, $1, $2, $3, $4, $5, $6, $7, $8, $9)
             ON CONFLICT (factory_id, singleton) DO UPDATE SET
                target_repository = EXCLUDED.target_repository,
                workflow_repository = EXCLUDED.workflow_repository,
                workflow_path = EXCLUDED.workflow_path,
                workflow_ref = EXCLUDED.workflow_ref,
                approval_connection_id = EXCLUDED.approval_connection_id,
                approval_guild_id = EXCLUDED.approval_guild_id,
                approval_channel_id = EXCLUDED.approval_channel_id,
                approval_thread_id = EXCLUDED.approval_thread_id,
                updated_at = now()",
        )
        .bind(&settings.target_repository)
        .bind(&settings.workflow_repository)
        .bind(&settings.workflow_path)
        .bind(&settings.workflow_ref)
        .bind(
            settings
                .approval_scope
                .as_ref()
                .map(|scope| scope.connection.as_str()),
        )
        .bind(
            settings
                .approval_scope
                .as_ref()
                .map(|scope| scope.guild_id.as_str()),
        )
        .bind(
            settings
                .approval_scope
                .as_ref()
                .map(|scope| scope.channel_id.as_str()),
        )
        .bind(
            settings
                .approval_scope
                .as_ref()
                .and_then(|scope| scope.thread_id.as_deref()),
        )
        .bind(factory_id.into_uuid())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn load_automation_settings(
        &self,
    ) -> Result<Option<AutomationSettingsRecord>, StoreError> {
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "SELECT target_repository, workflow_repository, workflow_path, workflow_ref,
                    approval_connection_id, approval_guild_id, approval_channel_id,
                    approval_thread_id
             FROM automation_settings WHERE factory_id = $1 AND singleton = true",
        )
        .bind(factory_id.into_uuid())
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            let connection: Option<String> = row.try_get("approval_connection_id")?;
            let approval_scope = if let Some(connection) = connection {
                Some(DiscordApprovalScopeRecord {
                    connection,
                    guild_id: row.try_get("approval_guild_id")?,
                    channel_id: row.try_get("approval_channel_id")?,
                    thread_id: row.try_get("approval_thread_id")?,
                })
            } else {
                None
            };
            Ok(AutomationSettingsRecord {
                target_repository: row.try_get("target_repository")?,
                workflow_repository: row.try_get("workflow_repository")?,
                workflow_path: row.try_get("workflow_path")?,
                workflow_ref: row.try_get("workflow_ref")?,
                approval_scope,
            })
        })
        .transpose()
    }

    pub async fn discord_approval_scope_is_ready(
        &self,
        scope: &DiscordApprovalScopeRecord,
    ) -> Result<bool, StoreError> {
        let factory_id = self.factory_id().await?;
        let thread_id = scope.thread_id.as_deref().unwrap_or("");
        let ready: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1
                FROM discord_connection_lifecycle lifecycle
                JOIN discord_connection_destinations destination
                  ON (destination.factory_id, destination.connection_id) =
                     (lifecycle.factory_id, lifecycle.connection_id)
                WHERE lifecycle.factory_id = $1
                  AND lifecycle.connection_id = $2
                  AND lifecycle.status = 'ready'
                  AND destination.guild_id = $3
                  AND destination.channel_id = $4
                  AND destination.thread_id = $5
            )",
        )
        .bind(factory_id.into_uuid())
        .bind(&scope.connection)
        .bind(&scope.guild_id)
        .bind(&scope.channel_id)
        .bind(thread_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(ready)
    }

    pub async fn save_model_provider_connection(
        &self,
        provider: &str,
        base_url: &str,
        selected_model: &str,
        secret_sha256: &[u8; 32],
    ) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "INSERT INTO model_provider_connections
                (provider, base_url, selected_model, secret_sha256, factory_id)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (factory_id, provider) DO UPDATE SET
                base_url = EXCLUDED.base_url,
                selected_model = EXCLUDED.selected_model,
                secret_sha256 = EXCLUDED.secret_sha256,
                updated_at = now()",
        )
        .bind(provider)
        .bind(base_url)
        .bind(selected_model)
        .bind(secret_sha256.as_slice())
        .bind(factory_id.into_uuid())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    pub async fn load_model_provider_connection(
        &self,
        provider: &str,
    ) -> Result<Option<ModelProviderConnectionRecord>, StoreError> {
        let factory_id = self.factory_id().await?;
        let row = sqlx::query(
            "SELECT provider, base_url, selected_model, secret_sha256
             FROM model_provider_connections WHERE factory_id = $1 AND provider = $2",
        )
        .bind(factory_id.into_uuid())
        .bind(provider)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|row| {
            let digest: Vec<u8> = row.try_get("secret_sha256")?;
            Ok(ModelProviderConnectionRecord {
                provider: row.try_get("provider")?,
                base_url: row.try_get("base_url")?,
                selected_model: row.try_get("selected_model")?,
                secret_sha256: digest.try_into().map_err(|_| StoreError::InvalidDigest)?,
            })
        })
        .transpose()
    }

    pub async fn delete_model_provider_connection(&self, provider: &str) -> Result<(), StoreError> {
        let factory_id = self.factory_id().await?;
        sqlx::query(
            "DELETE FROM model_provider_connections WHERE factory_id = $1 AND provider = $2",
        )
        .bind(factory_id.into_uuid())
        .bind(provider)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum SchemaVerificationError {
    #[error("database operation failed while verifying schema")]
    Database(#[from] sqlx::Error),
    #[error(
        "database schema is not at the exact application migration set; run the explicit migrator"
    )]
    MigrationSetMismatch,
    #[error("database migration {version} has an unexpected checksum or failed state")]
    MigrationMismatch { version: i64 },
}

pub async fn connect_and_verify_schema(
    database_url: &str,
) -> Result<PgPool, SchemaVerificationError> {
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect(database_url)
        .await?;
    verify_schema(&pool).await?;
    Ok(pool)
}

pub async fn verify_schema(pool: &PgPool) -> Result<(), SchemaVerificationError> {
    let exists: bool =
        sqlx::query_scalar("SELECT to_regclass('public._sqlx_migrations') IS NOT NULL")
            .fetch_one(pool)
            .await?;
    if !exists {
        return Err(SchemaVerificationError::MigrationSetMismatch);
    }

    let applied: Vec<(i64, Vec<u8>, bool)> =
        sqlx::query_as("SELECT version, checksum, success FROM _sqlx_migrations ORDER BY version")
            .fetch_all(pool)
            .await?;
    let expected: Vec<_> = MIGRATOR.iter().collect();
    if applied.len() != expected.len() {
        return Err(SchemaVerificationError::MigrationSetMismatch);
    }
    for ((version, checksum, success), migration) in applied.iter().zip(expected) {
        if *version != migration.version {
            return Err(SchemaVerificationError::MigrationSetMismatch);
        }
        if !success || checksum.as_slice() != migration.checksum.as_ref() {
            return Err(SchemaVerificationError::MigrationMismatch { version: *version });
        }
    }
    Ok(())
}

pub async fn connect_and_migrate(database_url: &str) -> Result<PgPool, sqlx::Error> {
    let pool = PgPoolOptions::new()
        .max_connections(10)
        .connect(database_url)
        .await?;

    MIGRATOR.run(&pool).await?;
    Ok(pool)
}

async fn load_node_in_transaction(
    transaction: &mut Transaction<'_, Postgres>,
    factory_id: FactoryId,
    run_id: RunId,
    node_id: &str,
) -> Result<NodeExecutionRecord, StoreError> {
    let row = sqlx::query(
        "SELECT run_id, node_id, status, attempt, output, output_schema_sha256, runtime_sha256
         FROM node_executions
         WHERE factory_id = $1 AND run_id = $2 AND node_id = $3",
    )
    .bind(factory_id.into_uuid())
    .bind(run_id.into_uuid())
    .bind(node_id)
    .fetch_optional(&mut **transaction)
    .await?
    .ok_or_else(|| StoreError::NodeNotFound {
        node_id: node_id.to_owned(),
    })?;

    decode_node(row)
}

async fn allocate_event_sequence(
    transaction: &mut Transaction<'_, Postgres>,
    factory_id: FactoryId,
    run_id: RunId,
) -> Result<i64, StoreError> {
    let row = sqlx::query(
        "UPDATE workflow_runs
         SET next_event_sequence = next_event_sequence + 1
         WHERE factory_id = $1 AND id = $2
         RETURNING next_event_sequence - 1 AS sequence",
    )
    .bind(factory_id.into_uuid())
    .bind(run_id.into_uuid())
    .fetch_optional(&mut **transaction)
    .await?
    .ok_or(StoreError::RunNotFound(run_id))?;

    Ok(row.try_get("sequence")?)
}

async fn insert_event(
    transaction: &mut Transaction<'_, Postgres>,
    factory_id: FactoryId,
    run_id: RunId,
    sequence: i64,
    kind: &str,
    payload: &Value,
) -> Result<(), StoreError> {
    sqlx::query(
        "INSERT INTO run_events (run_id, sequence, kind, payload, factory_id)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(run_id.into_uuid())
    .bind(sequence)
    .bind(kind)
    .bind(payload)
    .bind(factory_id.into_uuid())
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

fn decode_provider_operation(
    row: sqlx::postgres::PgRow,
) -> Result<ProviderOperationRecord, StoreError> {
    let digest: Vec<u8> = row.try_get("action_sha256")?;
    Ok(ProviderOperationRecord {
        id: row.try_get("id")?,
        run_id: RunId::from_uuid(row.try_get("run_id")?),
        node_id: row.try_get("node_id")?,
        provider: row.try_get("provider")?,
        idempotency_key: row.try_get("idempotency_key")?,
        action_sha256: digest.try_into().map_err(|_| StoreError::InvalidDigest)?,
        status: row.try_get("status")?,
        request: row.try_get("request")?,
        response: row.try_get("response")?,
    })
}

fn decode_external_work_item(
    row: sqlx::postgres::PgRow,
) -> Result<ExternalWorkItemRecord, StoreError> {
    Ok(ExternalWorkItemRecord {
        id: row.try_get("id")?,
        provider: row.try_get("provider")?,
        repository: row.try_get("repository")?,
        external_id: row.try_get("external_id")?,
        issue_number: row.try_get("issue_number")?,
        title: row.try_get("title")?,
        body: row.try_get("body")?,
        labels: row.try_get("labels")?,
        source: row.try_get("source")?,
        run_id: RunId::from_uuid(row.try_get("run_id")?),
        status_comment_sent: row.try_get("status_comment_sent")?,
    })
}

fn decode_node(row: sqlx::postgres::PgRow) -> Result<NodeExecutionRecord, StoreError> {
    let status: String = row.try_get("status")?;
    Ok(NodeExecutionRecord {
        run_id: RunId::from_uuid(row.try_get("run_id")?),
        node_id: row.try_get("node_id")?,
        status: NodeExecutionStatus::try_from(status.as_str())
            .map_err(StoreError::InvalidNodeStatus)?,
        attempt: row.try_get("attempt")?,
        output: row.try_get("output")?,
        output_schema_sha256: optional_digest(row.try_get("output_schema_sha256")?)?,
        runtime_sha256: optional_digest(row.try_get("runtime_sha256")?)?,
    })
}

fn optional_digest(value: Option<Vec<u8>>) -> Result<Option<[u8; 32]>, StoreError> {
    value
        .map(|digest| digest.try_into().map_err(|_| StoreError::InvalidDigest))
        .transpose()
}

fn decode_run(row: sqlx::postgres::PgRow) -> Result<RunRecord, StoreError> {
    let status: String = row.try_get("status")?;
    let digest: Vec<u8> = row.try_get("input_sha256")?;

    Ok(RunRecord {
        id: RunId::from_uuid(row.try_get("id")?),
        blueprint_version_id: BlueprintVersionId::from_uuid(row.try_get("blueprint_version_id")?),
        status: RunStatus::try_from(status.as_str())
            .map_err(|_| StoreError::InvalidStatus(status))?,
        input: row.try_get("input")?,
        input_sha256: digest.try_into().map_err(|_| StoreError::InvalidDigest)?,
        revision: row.try_get("revision")?,
    })
}

fn hex_digest(digest: &[u8; 32]) -> String {
    hex_bytes(digest)
}

fn hex_bytes(digest: impl AsRef<[u8]>) -> String {
    digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use autofactum_domain::{BlueprintVersionId, RunId, RunStatus};
    use serde_json::json;
    use sqlx::PgPool;

    use super::{
        AutomationSettingsRecord, DiscordApprovalScopeRecord, MIGRATOR, NewBlueprintVersion,
        NewRun, PgRunRepository, StoreError,
    };

    #[test]
    fn embeds_all_migrations() {
        let versions: Vec<i64> = MIGRATOR.iter().map(|migration| migration.version).collect();
        assert_eq!(
            versions,
            [
                1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23,
            ]
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn inspected_manual_decisions_match_only_the_unexpired_pending_row(pool: PgPool) {
        let repo = PgRunRepository::new(pool.clone());
        let blueprint = BlueprintVersionId::new();
        repo.insert_blueprint_version(&NewBlueprintVersion {
            id: blueprint,
            name: "inspection-test".into(),
            version: "test".into(),
            definition: json!({}),
            content_sha256: [1; 32],
        })
        .await
        .unwrap();
        for approve in [true, false] {
            let run = RunId::new();
            let digest = [2; 32];
            repo.create_run(&NewRun {
                id: run,
                blueprint_version_id: blueprint,
                input: json!({}),
                input_sha256: [3; 32],
            })
            .await
            .unwrap();
            sqlx::query("UPDATE workflow_runs SET status='running' WHERE id=$1")
                .bind(run.into_uuid())
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query(
                "INSERT INTO node_executions (run_id,node_id,status) VALUES ($1,'pr','pending')",
            )
            .bind(run.into_uuid())
            .execute(&pool)
            .await
            .unwrap();
            repo.request_node_approval(run, "pr", "manual", &digest)
                .await
                .unwrap();
            let request = repo
                .pending_manual_request_id(run, "pr", &digest)
                .await
                .unwrap()
                .unwrap();
            for (node, expected, id) in [
                ("test", digest, request),
                ("pr", [0; 32], request),
                ("pr", digest, uuid::Uuid::now_v7()),
            ] {
                assert!(matches!(
                    repo.decide_inspected_manual_request(
                        run, node, &expected, id, "fixture", approve
                    )
                    .await,
                    Err(StoreError::ApprovalMismatch)
                ));
            }
            sqlx::query(
                "UPDATE approval_requests SET expires_at=now()-interval '1 second' WHERE id=$1",
            )
            .bind(request)
            .execute(&pool)
            .await
            .unwrap();
            assert!(
                repo.pending_manual_request_id(run, "pr", &digest)
                    .await
                    .unwrap()
                    .is_none()
            );
            let decide = || {
                repo.decide_inspected_manual_request(
                    run, "pr", &digest, request, "fixture", approve,
                )
            };
            assert!(matches!(decide().await, Err(StoreError::ApprovalMismatch)));
            sqlx::query(
                "UPDATE approval_requests SET expires_at=now()+interval '1 minute' WHERE id=$1",
            )
            .bind(request)
            .execute(&pool)
            .await
            .unwrap();
            assert_eq!(
                decide().await.unwrap().status,
                if approve {
                    RunStatus::Running
                } else {
                    RunStatus::Failed
                }
            );
            assert!(matches!(decide().await, Err(StoreError::ApprovalMismatch)));
            let events = repo.load_events(run).await.unwrap();
            let decisions: Vec<_> = events
                .iter()
                .filter(|e| matches!(e.kind.as_str(), "approval.approved" | "approval.rejected"))
                .collect();
            assert_eq!(decisions.len(), 1);
            assert_eq!(
                decisions[0].kind,
                if approve {
                    "approval.approved"
                } else {
                    "approval.rejected"
                }
            );
            assert_eq!(decisions[0].payload["decided_by"], "fixture");
        }
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn automation_discord_scope_is_durable_and_must_remain_allowlisted(pool: PgPool) {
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
        let scope = DiscordApprovalScopeRecord {
            connection: "production".into(),
            guild_id: "456".into(),
            channel_id: "789".into(),
            thread_id: None,
        };
        assert!(
            repository
                .discord_approval_scope_is_ready(&scope)
                .await
                .unwrap()
        );
        let settings = AutomationSettingsRecord {
            target_repository: "example/project".into(),
            workflow_repository: "example/workflows".into(),
            workflow_path: "workflows/issue-to-pr.yaml".into(),
            workflow_ref: "main".into(),
            approval_scope: Some(scope.clone()),
        };
        repository
            .save_automation_settings(&settings)
            .await
            .unwrap();
        drop(repository);

        let restarted = PgRunRepository::new(pool.clone());
        assert_eq!(
            restarted.load_automation_settings().await.unwrap(),
            Some(settings)
        );
        sqlx::query(
            "UPDATE discord_connection_lifecycle
             SET status = 'disconnected' WHERE connection_id = 'production'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(
            !restarted
                .discord_approval_scope_is_ready(&scope)
                .await
                .unwrap()
        );
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn run_state_and_events_survive_repository_restart(pool: PgPool) {
        let blueprint_id = BlueprintVersionId::new();
        let run_id = RunId::new();
        let repository = PgRunRepository::new(pool.clone());

        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: blueprint_id,
                name: "investigation-to-spec".into(),
                version: "test".into(),
                definition: json!({"nodes": []}),
                content_sha256: [1; 32],
            })
            .await
            .expect("blueprint is stored");

        let created = repository
            .create_run(&NewRun {
                id: run_id,
                blueprint_version_id: blueprint_id,
                input: json!({"proposal": "durable runs"}),
                input_sha256: [2; 32],
            })
            .await
            .expect("run is created");
        assert_eq!(created.revision, 1);
        assert_eq!(created.status, RunStatus::Pending);

        drop(repository);
        let restarted = PgRunRepository::new(pool);
        let loaded = restarted.load_run(run_id).await.expect("run reloads");
        assert_eq!(loaded, created);

        let running = restarted
            .transition_run(
                run_id,
                loaded.revision,
                RunStatus::Pending,
                RunStatus::Running,
                "run.started",
                &json!({"worker": "fixture"}),
            )
            .await
            .expect("transition commits");
        assert_eq!(running.revision, 2);
        assert_eq!(running.status, RunStatus::Running);

        let events = restarted.load_events(run_id).await.expect("events load");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].sequence, 1);
        assert_eq!(events[0].kind, "run.created");
        assert_eq!(events[1].sequence, 2);
        assert_eq!(events[1].kind, "run.started");
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn ensure_run_is_idempotent_and_rejects_conflicting_input(pool: PgPool) {
        let repository = PgRunRepository::new(pool);
        let blueprint_id = BlueprintVersionId::new();
        let run_id = RunId::new();
        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: blueprint_id,
                name: "idempotent-run".into(),
                version: "test".into(),
                definition: json!({}),
                content_sha256: [9; 32],
            })
            .await
            .unwrap();
        let run = NewRun {
            id: run_id,
            blueprint_version_id: blueprint_id,
            input: json!({"issue": 28}),
            input_sha256: [10; 32],
        };
        let first = repository.ensure_run(&run).await.unwrap();
        let replay = repository.ensure_run(&run).await.unwrap();
        assert_eq!(first, replay);
        assert_eq!(repository.load_events(run_id).await.unwrap().len(), 1);

        let error = repository
            .ensure_run(&NewRun {
                input: json!({"issue": 29}),
                input_sha256: [11; 32],
                ..run
            })
            .await
            .expect_err("conflicting replay is rejected");
        assert!(matches!(error, StoreError::RunConflict));
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn stale_transition_writes_nothing(pool: PgPool) {
        let repository = PgRunRepository::new(pool);
        let blueprint_id = BlueprintVersionId::new();
        let run_id = RunId::new();

        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: blueprint_id,
                name: "stale-test".into(),
                version: "test".into(),
                definition: json!({}),
                content_sha256: [3; 32],
            })
            .await
            .unwrap();
        repository
            .create_run(&NewRun {
                id: run_id,
                blueprint_version_id: blueprint_id,
                input: json!({}),
                input_sha256: [4; 32],
            })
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

        let error = repository
            .transition_run(
                run_id,
                1,
                RunStatus::Pending,
                RunStatus::Running,
                "run.started-again",
                &json!({}),
            )
            .await
            .expect_err("stale transition fails");
        assert!(matches!(
            error,
            StoreError::StaleRevision {
                expected: 1,
                actual: 2
            }
        ));

        let events = repository.load_events(run_id).await.unwrap();
        assert_eq!(events.len(), 2);
    }

    #[sqlx::test(migrations = "./migrations")]
    async fn invalid_transition_writes_nothing(pool: PgPool) {
        let repository = PgRunRepository::new(pool);
        let blueprint_id = BlueprintVersionId::new();
        let run_id = RunId::new();

        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: blueprint_id,
                name: "invalid-test".into(),
                version: "test".into(),
                definition: json!({}),
                content_sha256: [5; 32],
            })
            .await
            .unwrap();
        repository
            .create_run(&NewRun {
                id: run_id,
                blueprint_version_id: blueprint_id,
                input: json!({}),
                input_sha256: [6; 32],
            })
            .await
            .unwrap();

        let error = repository
            .transition_run(
                run_id,
                1,
                RunStatus::Pending,
                RunStatus::Succeeded,
                "run.succeeded",
                &json!({}),
            )
            .await
            .expect_err("invalid transition fails");
        assert!(matches!(error, StoreError::InvalidTransition { .. }));

        let loaded = repository.load_run(run_id).await.unwrap();
        assert_eq!(loaded.status, RunStatus::Pending);
        assert_eq!(loaded.revision, 1);
        assert_eq!(repository.load_events(run_id).await.unwrap().len(), 1);
    }
}
