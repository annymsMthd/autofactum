use std::{collections::HashMap, path::PathBuf};

use autofactum_discord_adapter::{
    DiscordConnectionService, DiscordControlPort, DiscordReactionPort, DiscordReactionService,
    MessageDeliveryPort, MessageDestination, SendMessageRequest,
};
use autofactum_domain::{ApprovalSubject, RunId, RunStatus};
use autofactum_github_adapter::{
    GithubCredentialProvider, GithubOutputError, GithubPullRequestReviewApi,
    PullRequestApprovalPolicy,
};
use autofactum_storage::{NodeExecutionStatus, PgRunRepository, StoreError};
use autofactum_workflow_schema::{
    HumanApprovalAdapter, HumanApprovalConfig, WorkflowBundle, validate_registered_node,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Row, pool::PoolConnection};
use thiserror::Error;
use uuid::Uuid;

const APPROVE: &str = "✅";
const REJECT: &str = "❌";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HumanApprovalTickOutcome {
    Idle,
    Advanced,
}

pub struct HumanApprovalWorker<D, G, C> {
    repository: PgRunRepository,
    pool: PgPool,
    connections: DiscordConnectionService<D>,
    reactions: DiscordReactionService<D>,
    delivery: D,
    github: G,
    github_credentials: C,
}

impl<D, G, C> HumanApprovalWorker<D, G, C>
where
    D: Clone + DiscordControlPort + DiscordReactionPort + MessageDeliveryPort,
    G: GithubPullRequestReviewApi,
    C: GithubCredentialProvider,
{
    pub fn new(
        repository: PgRunRepository,
        pool: PgPool,
        provider: D,
        secret_directory: PathBuf,
        github: G,
        github_credentials: C,
    ) -> Self {
        Self {
            repository: repository.clone(),
            pool: pool.clone(),
            connections: DiscordConnectionService::new_with_repository(
                pool.clone(),
                provider.clone(),
                secret_directory.clone(),
                repository.clone(),
            ),
            reactions: DiscordReactionService::new_with_repository(
                pool,
                provider.clone(),
                secret_directory,
                repository,
            ),
            delivery: provider,
            github,
            github_credentials,
        }
    }

    pub async fn tick(&self) -> Result<HumanApprovalTickOutcome, HumanApprovalWorkerError> {
        if self.consume_one_decision().await? {
            return Ok(HumanApprovalTickOutcome::Advanced);
        }
        if self.ensure_one_watch().await? {
            return Ok(HumanApprovalTickOutcome::Advanced);
        }
        if self.deliver_one_request().await? {
            return Ok(HumanApprovalTickOutcome::Advanced);
        }
        if self.create_one_gate().await? {
            return Ok(HumanApprovalTickOutcome::Advanced);
        }
        Ok(HumanApprovalTickOutcome::Idle)
    }

    async fn create_one_gate(&self) -> Result<bool, HumanApprovalWorkerError> {
        let factory_id = self.repository.factory_id().await?.into_uuid();
        for run in self.repository.list_active_runs(50).await? {
            if run.status != RunStatus::Running {
                continue;
            }
            let pinned = self
                .repository
                .load_blueprint_version(run.blueprint_version_id)
                .await?;
            let bundle: WorkflowBundle = serde_json::from_value(pinned.definition)?;
            if autofactum_worker::candidate_workflow(&bundle) {
                continue;
            }
            let executions = self.repository.load_node_executions(run.id).await?;
            let by_id = executions
                .iter()
                .map(|execution| (execution.node_id.as_str(), execution))
                .collect::<HashMap<_, _>>();
            let outputs = executions
                .iter()
                .filter_map(|execution| {
                    execution
                        .output
                        .clone()
                        .map(|output| (execution.node_id.clone(), output))
                })
                .collect::<HashMap<_, _>>();
            let candidate = bundle.workflow.spec.nodes.iter().find(|node| {
                node.machine == "gate.human-approval"
                    && matches!(
                        by_id
                            .get(node.id.as_str())
                            .map(|execution| execution.status),
                        Some(NodeExecutionStatus::Pending)
                    )
                    && node.needs.iter().all(|dependency| {
                        matches!(
                            by_id
                                .get(dependency.as_str())
                                .map(|execution| execution.status),
                            Some(NodeExecutionStatus::Succeeded)
                        )
                    })
            });
            let Some(node) = candidate else {
                continue;
            };
            let resolved = bundle.resolve_with(node, &run.input, &outputs)?;
            validate_registered_node("gate.human-approval", &resolved)?;
            let config: HumanApprovalConfig = serde_json::from_value(resolved)?;
            if !config.adapters.contains(&HumanApprovalAdapter::Discord) {
                continue;
            }
            if config.required_approvals != 1 {
                return Err(HumanApprovalWorkerError::UnsupportedApprovalCount);
            }
            let scope = config
                .discord
                .as_ref()
                .ok_or(HumanApprovalWorkerError::MissingDiscordScope)?;
            let action_sha256 = parse_digest(&config.action_sha256)?;
            let subject = ApprovalSubject {
                contract_version: config.contract_version.clone(),
                run_id: run.id,
                node_id: node.id.clone(),
                repository: config.repository.clone(),
                pull_request_number: config.pull_request_number,
                expected_head_sha: config.expected_head_sha.clone(),
                action_sha256: config.action_sha256.to_ascii_lowercase(),
                policy_version: config.policy_version.clone(),
            };
            let subject_value = serde_json::to_value(&subject)?;
            let subject_sha256 = subject.digest();
            let mut transaction = self.pool.begin().await?;
            sqlx::query(
                "SELECT id FROM workflow_runs WHERE factory_id = $1 AND id = $2 FOR UPDATE",
            )
            .bind(factory_id)
            .bind(run.id.into_uuid())
            .fetch_one(&mut *transaction)
            .await?;
            let inserted = sqlx::query(
                "INSERT INTO human_approval_gates
                    (run_id, node_id, contract_version, policy_version, subject,
                     subject_sha256, action_sha256, repository, pull_request_number,
                     expected_head_sha, discord_connection_id, discord_guild_id,
                     discord_channel_id, discord_thread_id, factory_id)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15)
                 ON CONFLICT (factory_id, run_id, node_id) DO NOTHING
                 RETURNING run_id",
            )
            .bind(run.id.into_uuid())
            .bind(&node.id)
            .bind(&config.contract_version)
            .bind(&config.policy_version)
            .bind(&subject_value)
            .bind(subject_sha256.as_slice())
            .bind(action_sha256.as_slice())
            .bind(&config.repository)
            .bind(
                config
                    .pull_request_number
                    .and_then(|value| i64::try_from(value).ok()),
            )
            .bind(&config.expected_head_sha)
            .bind(&scope.connection)
            .bind(&scope.guild_id)
            .bind(&scope.channel_id)
            .bind(scope.thread_id.as_deref().unwrap_or(""))
            .bind(factory_id)
            .fetch_optional(&mut *transaction)
            .await?
            .is_some();
            if !inserted {
                let row = sqlx::query(
                    "SELECT subject_sha256, action_sha256, policy_version
                     FROM human_approval_gates
                     WHERE factory_id = $1 AND run_id = $2 AND node_id = $3",
                )
                .bind(factory_id)
                .bind(run.id.into_uuid())
                .bind(&node.id)
                .fetch_one(&mut *transaction)
                .await?;
                let persisted_subject: Vec<u8> = row.try_get("subject_sha256")?;
                let persisted_action: Option<Vec<u8>> = row.try_get("action_sha256")?;
                let persisted_policy: String = row.try_get("policy_version")?;
                if persisted_subject.as_slice() != subject_sha256
                    || persisted_action.as_deref() != Some(action_sha256.as_slice())
                    || persisted_policy != config.policy_version
                {
                    return Err(HumanApprovalWorkerError::SubjectConflict);
                }
                transaction.commit().await?;
                return Ok(false);
            }
            let node_changed = sqlx::query(
                "UPDATE node_executions SET status = 'awaiting_approval', updated_at = now()
                 WHERE factory_id = $1 AND run_id = $2 AND node_id = $3
                   AND status = 'pending'",
            )
            .bind(factory_id)
            .bind(run.id.into_uuid())
            .bind(&node.id)
            .execute(&mut *transaction)
            .await?;
            let run_changed = sqlx::query(
                "UPDATE workflow_runs
                 SET status = 'awaiting_approval', revision = revision + 1, updated_at = now()
                 WHERE factory_id = $1 AND id = $2 AND status = 'running'",
            )
            .bind(factory_id)
            .bind(run.id.into_uuid())
            .execute(&mut *transaction)
            .await?;
            if node_changed.rows_affected() != 1 || run_changed.rows_affected() != 1 {
                return Err(HumanApprovalWorkerError::StateConflict);
            }
            insert_event(
                &mut transaction,
                factory_id,
                run.id,
                "human_approval.requested",
                &json!({
                    "node_id": node.id,
                    "policy_version": config.policy_version,
                    "action_sha256": config.action_sha256.to_ascii_lowercase(),
                    "subject_sha256": subject.digest_hex(),
                    "repository": config.repository,
                    "pull_request_number": config.pull_request_number,
                    "expected_head_sha": config.expected_head_sha,
                    "source": "discord"
                }),
            )
            .await?;
            transaction.commit().await?;
            return Ok(true);
        }
        Ok(false)
    }

    async fn deliver_one_request(&self) -> Result<bool, HumanApprovalWorkerError> {
        let factory_id = self.repository.factory_id().await?.into_uuid();
        let row = sqlx::query(
            "SELECT run_id, node_id, subject, subject_sha256, action_sha256,
                    policy_version, repository, pull_request_number, expected_head_sha,
                    discord_connection_id, discord_guild_id, discord_channel_id,
                    discord_thread_id
             FROM human_approval_gates g
             JOIN discord_connection_lifecycle c
               ON (c.factory_id, c.connection_id) =
                  (g.factory_id, g.discord_connection_id)
             WHERE g.factory_id = $1 AND g.status = 'waiting'
               AND g.delivery_id IS NULL AND g.discord_connection_id IS NOT NULL
               AND c.status = 'ready' AND c.quarantine_reason IS NULL
             ORDER BY g.created_at, g.run_id, g.node_id LIMIT 1",
        )
        .bind(factory_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let run_uuid: Uuid = row.try_get("run_id")?;
        let run_id = RunId::from_uuid(run_uuid);
        let node_id: String = row.try_get("node_id")?;
        let subject: Value = row.try_get("subject")?;
        let subject_sha256: Vec<u8> = row.try_get("subject_sha256")?;
        let action_sha256: Option<Vec<u8>> = row.try_get("action_sha256")?;
        let connection_id: String = row.try_get("discord_connection_id")?;
        let thread_id: String = row.try_get("discord_thread_id")?;
        let destination = MessageDestination {
            guild_id: row.try_get("discord_guild_id")?,
            channel_id: row.try_get("discord_channel_id")?,
            thread_id: (!thread_id.is_empty()).then_some(thread_id),
        };
        if !self
            .connections
            .destination_allowed(&connection_id, &destination)
            .await?
        {
            self.record_mismatch(run_id, &node_id, "destination_not_allowed")
                .await?;
            return Ok(true);
        }
        let subject_hex = hex(&subject_sha256);
        let action_hex = action_sha256
            .as_deref()
            .map(hex)
            .ok_or(HumanApprovalWorkerError::InvalidStoredDigest)?;
        let policy: String = row.try_get("policy_version")?;
        let repository: Option<String> = row.try_get("repository")?;
        let pull_request_number: Option<i64> = row.try_get("pull_request_number")?;
        let head: Option<String> = row.try_get("expected_head_sha")?;
        let content = approval_message(
            run_uuid,
            &node_id,
            &policy,
            &action_hex,
            &subject_hex,
            repository.as_deref(),
            pull_request_number,
            head.as_deref(),
        );
        let idempotency_key = format!("discord-approval:{subject_hex}");
        let request_sha256: [u8; 32] = Sha256::digest(serde_json::to_vec(&json!({
            "destination": destination,
            "content": content,
            "idempotency_key": idempotency_key
        }))?)
        .into();
        let destination_value = serde_json::to_value(&destination)?;
        let mut database = self.pool.acquire().await?;
        let lock_key = advisory_lock_key(&idempotency_key);
        let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(lock_key)
            .fetch_one(&mut *database)
            .await?;
        if !acquired {
            return Ok(false);
        }
        let delivery = self
            .deliver_request_locked(
                &mut database,
                run_id,
                &node_id,
                &connection_id,
                destination,
                content,
                &idempotency_key,
                &request_sha256,
                &destination_value,
                factory_id,
            )
            .await;
        let _: bool = sqlx::query_scalar("SELECT pg_advisory_unlock($1)")
            .bind(lock_key)
            .fetch_one(&mut *database)
            .await?;
        let (delivery_id, _provider_message_id) = delivery?;
        let changed = sqlx::query(
            "UPDATE human_approval_gates SET delivery_id = $3
             WHERE factory_id = $4 AND run_id = $1 AND node_id = $2
               AND status = 'waiting' AND delivery_id IS NULL",
        )
        .bind(run_uuid)
        .bind(&node_id)
        .bind(delivery_id)
        .bind(factory_id)
        .execute(&self.pool)
        .await?;
        if changed.rows_affected() == 0 {
            let existing: Option<Uuid> = sqlx::query_scalar(
                "SELECT delivery_id FROM human_approval_gates
                 WHERE factory_id = $3 AND run_id = $1 AND node_id = $2",
            )
            .bind(run_uuid)
            .bind(&node_id)
            .bind(factory_id)
            .fetch_one(&self.pool)
            .await?;
            if existing != Some(delivery_id) {
                return Err(HumanApprovalWorkerError::DeliveryConflict);
            }
        }
        let _ = subject;
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    async fn deliver_request_locked(
        &self,
        database: &mut PoolConnection<Postgres>,
        run_id: RunId,
        node_id: &str,
        connection_id: &str,
        destination: MessageDestination,
        content: String,
        idempotency_key: &str,
        request_sha256: &[u8; 32],
        destination_value: &Value,
        factory_id: Uuid,
    ) -> Result<(Uuid, String), HumanApprovalWorkerError> {
        let inserted = sqlx::query(
            "INSERT INTO provider_deliveries
                (id, run_id, node_id, provider, connection_id, idempotency_key,
                 destination, request_sha256, factory_id)
             VALUES ($1, $2, $3, 'discord', $4, $5, $6, $7, $8)
             ON CONFLICT (factory_id, provider, idempotency_key) DO NOTHING
             RETURNING id",
        )
        .bind(Uuid::now_v7())
        .bind(run_id.into_uuid())
        .bind(node_id)
        .bind(connection_id)
        .bind(idempotency_key)
        .bind(destination_value)
        .bind(request_sha256.as_slice())
        .bind(factory_id)
        .fetch_optional(&mut **database)
        .await?
        .is_some();
        let delivery = sqlx::query(
            "SELECT id, run_id, node_id, connection_id, destination,
                    request_sha256, provider_message_id, status
             FROM provider_deliveries
             WHERE factory_id = $1 AND provider = 'discord' AND idempotency_key = $2",
        )
        .bind(factory_id)
        .bind(idempotency_key)
        .fetch_one(&mut **database)
        .await?;
        let delivery_id: Uuid = delivery.try_get("id")?;
        let persisted_digest: Vec<u8> = delivery.try_get("request_sha256")?;
        if delivery.try_get::<Uuid, _>("run_id")? != run_id.into_uuid()
            || delivery.try_get::<String, _>("node_id")? != node_id
            || delivery.try_get::<String, _>("connection_id")? != connection_id
            || delivery.try_get::<Value, _>("destination")? != *destination_value
            || persisted_digest.as_slice() != request_sha256
        {
            return Err(HumanApprovalWorkerError::DeliveryConflict);
        }
        match delivery.try_get::<String, _>("status")?.as_str() {
            "succeeded" => Ok((
                delivery_id,
                delivery
                    .try_get::<Option<String>, _>("provider_message_id")?
                    .ok_or(HumanApprovalWorkerError::MissingDeliveryReceipt)?,
            )),
            "reserved" if inserted => {
                let credential = self.connections.credential(connection_id).await?;
                let receipt = self
                    .delivery
                    .send_message(
                        &credential,
                        &SendMessageRequest {
                            destination,
                            content,
                            reply_to_message_id: None,
                            idempotency_key: idempotency_key.to_owned(),
                        },
                    )
                    .await?;
                let updated = sqlx::query(
                    "UPDATE provider_deliveries
                     SET status = 'succeeded', provider_message_id = $3, updated_at = now()
                     WHERE factory_id = $1 AND id = $2 AND status = 'reserved'
                     RETURNING id",
                )
                .bind(factory_id)
                .bind(delivery_id)
                .bind(&receipt.provider_message_id)
                .fetch_optional(&mut **database)
                .await?;
                if updated.is_none() {
                    return Err(HumanApprovalWorkerError::DeliveryConflict);
                }
                Ok((delivery_id, receipt.provider_message_id))
            }
            "reserved" => {
                self.record_mismatch(run_id, node_id, "delivery_outcome_uncertain")
                    .await?;
                Err(HumanApprovalWorkerError::UnresolvedDelivery)
            }
            _ => Err(HumanApprovalWorkerError::DeliveryConflict),
        }
    }

    async fn ensure_one_watch(&self) -> Result<bool, HumanApprovalWorkerError> {
        let factory_id = self.repository.factory_id().await?.into_uuid();
        let row = sqlx::query(
            "SELECT g.run_id, g.node_id, g.discord_connection_id,
                    g.discord_guild_id, g.discord_channel_id, g.discord_thread_id,
                    g.delivery_id, d.provider_message_id
             FROM human_approval_gates g
             JOIN provider_deliveries d
               ON (d.factory_id, d.id) = (g.factory_id, g.delivery_id)
             JOIN discord_connection_lifecycle c
               ON (c.factory_id, c.connection_id) =
                  (g.factory_id, g.discord_connection_id)
             WHERE g.factory_id = $1
               AND g.status = 'waiting' AND g.reaction_watch_id IS NULL
               AND d.status = 'succeeded' AND d.provider_message_id IS NOT NULL
               AND c.status = 'ready' AND c.quarantine_reason IS NULL
             ORDER BY g.created_at, g.run_id, g.node_id LIMIT 1",
        )
        .bind(factory_id)
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let run_id: Uuid = row.try_get("run_id")?;
        let node_id: String = row.try_get("node_id")?;
        let connection_id: String = row.try_get("discord_connection_id")?;
        let thread_id: String = row.try_get("discord_thread_id")?;
        let destination = MessageDestination {
            guild_id: row.try_get("discord_guild_id")?,
            channel_id: row.try_get("discord_channel_id")?,
            thread_id: (!thread_id.is_empty()).then_some(thread_id),
        };
        let delivery_id: Uuid = row.try_get("delivery_id")?;
        let message_id: String = row.try_get("provider_message_id")?;
        let watch_id = self
            .reactions
            .create_watch(&connection_id, destination.clone(), &message_id)
            .await?;
        let mut transaction = self.pool.begin().await?;
        let attached = sqlx::query(
            "UPDATE discord_reaction_watches
             SET gate_run_id = $2, gate_node_id = $3, delivery_id = $4,
                 updated_at = now()
             WHERE factory_id = $10 AND id = $1
               AND connection_id = $5 AND guild_id = $6 AND channel_id = $7
               AND thread_id = $8 AND provider_message_id = $9
               AND (gate_run_id IS NULL OR
                    (gate_run_id = $2 AND gate_node_id = $3 AND delivery_id = $4))",
        )
        .bind(watch_id)
        .bind(run_id)
        .bind(&node_id)
        .bind(delivery_id)
        .bind(&connection_id)
        .bind(&destination.guild_id)
        .bind(&destination.channel_id)
        .bind(destination.thread_id.as_deref().unwrap_or(""))
        .bind(&message_id)
        .bind(factory_id)
        .execute(&mut *transaction)
        .await?;
        if attached.rows_affected() != 1 {
            return Err(HumanApprovalWorkerError::WatchConflict);
        }
        sqlx::query(
            "UPDATE human_approval_gates SET reaction_watch_id = $3
             WHERE factory_id = $5 AND run_id = $1 AND node_id = $2
               AND delivery_id = $4 AND status = 'waiting' AND reaction_watch_id IS NULL",
        )
        .bind(run_id)
        .bind(&node_id)
        .bind(watch_id)
        .bind(delivery_id)
        .bind(factory_id)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(true)
    }

    async fn consume_one_decision(&self) -> Result<bool, HumanApprovalWorkerError> {
        let factory_id = self.repository.factory_id().await?.into_uuid();
        let mut transaction = self.pool.begin().await?;
        let candidate = sqlx::query(
            "SELECT i.id AS interaction_row_id, i.provider_interaction_id,
                    i.provider_subject, i.human_identity_id, i.emoji,
                    g.run_id, g.node_id, g.subject, g.subject_sha256,
                    g.action_sha256, g.policy_version, g.repository,
                    g.pull_request_number, g.expected_head_sha,
                    g.discord_connection_id, g.discord_guild_id,
                    g.discord_channel_id, g.discord_thread_id,
                    g.reaction_watch_id, d.provider_message_id
             FROM provider_interactions i
             JOIN discord_reaction_watches w
               ON w.factory_id = i.factory_id
              AND w.connection_id = i.connection_id
              AND w.provider_message_id = i.provider_message_id
              AND w.guild_id = i.guild_id
              AND w.channel_id = i.channel_id
              AND w.thread_id = COALESCE(i.thread_id, '')
             JOIN human_approval_gates g
               ON g.factory_id = w.factory_id
              AND g.run_id = w.gate_run_id AND g.node_id = w.gate_node_id
              AND g.reaction_watch_id = w.id
             JOIN provider_deliveries d
               ON (d.factory_id, d.id) = (g.factory_id, g.delivery_id)
             JOIN discord_connection_lifecycle c
               ON (c.factory_id, c.connection_id) =
                  (g.factory_id, g.discord_connection_id)
             WHERE i.factory_id = $1
               AND i.provider = 'discord' AND i.kind = 'reaction'
               AND i.trusted = true AND i.consumed_at IS NULL
               AND i.emoji IN ('✅', '❌') AND g.status = 'waiting'
               AND w.status = 'active'
               AND c.status = 'ready' AND c.quarantine_reason IS NULL
             ORDER BY i.received_at, i.id
             LIMIT 1
             FOR UPDATE OF i, g, w",
        )
        .bind(factory_id)
        .fetch_optional(&mut *transaction)
        .await?;
        let Some(candidate) = candidate else {
            transaction.commit().await?;
            return Ok(false);
        };
        let interaction_row_id: Uuid = candidate.try_get("interaction_row_id")?;
        let provider_subject: String = candidate.try_get("provider_subject")?;
        let recorded_human: Option<Uuid> = candidate.try_get("human_identity_id")?;
        let connection_id: String = candidate.try_get("discord_connection_id")?;
        let guild_id: String = candidate.try_get("discord_guild_id")?;
        let identity = sqlx::query(
            "SELECT human_identity_id
             FROM provider_identity_links
             WHERE factory_id = $1 AND provider = 'discord' AND provider_subject = $2
               AND connection_id = $3 AND guild_id = $4
               AND lifecycle_state = 'active'
               AND verification_provenance IS NOT NULL AND verified_at IS NOT NULL
             FOR SHARE",
        )
        .bind(factory_id)
        .bind(&provider_subject)
        .bind(&connection_id)
        .bind(&guild_id)
        .fetch_optional(&mut *transaction)
        .await?;
        let durable_human = identity
            .as_ref()
            .map(|row| row.try_get::<Uuid, _>("human_identity_id"))
            .transpose()?;
        if durable_human.is_none() || durable_human != recorded_human {
            mark_mismatch(
                &mut transaction,
                factory_id,
                interaction_row_id,
                candidate.try_get("run_id")?,
                candidate.try_get("node_id")?,
                "identity_not_active",
            )
            .await?;
            transaction.commit().await?;
            return Ok(true);
        }
        let human_identity_id = durable_human.expect("checked");
        let repository: Option<String> = candidate.try_get("repository")?;
        let pull_request_number: Option<i64> = candidate.try_get("pull_request_number")?;
        let expected_head_sha: Option<String> = candidate.try_get("expected_head_sha")?;
        if let (Some(repository), Some(number), Some(expected_head_sha)) =
            (&repository, pull_request_number, &expected_head_sha)
        {
            let number =
                u64::try_from(number).map_err(|_| HumanApprovalWorkerError::InvalidPullRequest)?;
            let token = self.github_credentials.resolve(repository).await?;
            let observation = self
                .github
                .observe_pull_request_approval(
                    &token,
                    repository,
                    number,
                    expected_head_sha,
                    &PullRequestApprovalPolicy {
                        required_approvals: 0,
                        require_status_checks: false,
                        allow_draft: false,
                    },
                )
                .await?;
            if !observation.satisfied {
                mark_mismatch(
                    &mut transaction,
                    factory_id,
                    interaction_row_id,
                    candidate.try_get("run_id")?,
                    candidate.try_get("node_id")?,
                    &observation.reason,
                )
                .await?;
                transaction.commit().await?;
                return Ok(true);
            }
            match observation.author_account_type.as_str() {
                "Bot" | "App" => {}
                "User" => {
                    let author_human: Option<Uuid> = sqlx::query_scalar(
                        "SELECT human_identity_id FROM provider_identity_links
                         WHERE factory_id = $1 AND provider = 'github'
                           AND provider_subject = $2 AND lifecycle_state = 'active'
                           AND verification_provenance IS NOT NULL
                           AND verified_at IS NOT NULL",
                    )
                    .bind(factory_id)
                    .bind(&observation.author_login)
                    .fetch_optional(&mut *transaction)
                    .await?;
                    let mismatch = match author_human {
                        Some(author) if author == human_identity_id => Some("pull_request_author"),
                        Some(_) => None,
                        None => Some("pull_request_author_unverified"),
                    };
                    if let Some(reason) = mismatch {
                        mark_mismatch(
                            &mut transaction,
                            factory_id,
                            interaction_row_id,
                            candidate.try_get("run_id")?,
                            candidate.try_get("node_id")?,
                            reason,
                        )
                        .await?;
                        transaction.commit().await?;
                        return Ok(true);
                    }
                }
                _ => {
                    mark_mismatch(
                        &mut transaction,
                        factory_id,
                        interaction_row_id,
                        candidate.try_get("run_id")?,
                        candidate.try_get("node_id")?,
                        "pull_request_author_unverified",
                    )
                    .await?;
                    transaction.commit().await?;
                    return Ok(true);
                }
            }
        }
        if let (Some(repository), Some(number)) = (&repository, pull_request_number) {
            let excluded: Option<String> = sqlx::query_scalar(
                "SELECT reason FROM human_approval_ineligible_identities
                 WHERE factory_id = $1 AND repository = $2 AND pull_request_number = $3
                   AND human_identity_id = $4
                 ORDER BY reason LIMIT 1",
            )
            .bind(factory_id)
            .bind(repository)
            .bind(number)
            .bind(human_identity_id)
            .fetch_optional(&mut *transaction)
            .await?;
            if let Some(reason) = excluded {
                mark_mismatch(
                    &mut transaction,
                    factory_id,
                    interaction_row_id,
                    candidate.try_get("run_id")?,
                    candidate.try_get("node_id")?,
                    &reason,
                )
                .await?;
                transaction.commit().await?;
                return Ok(true);
            }
        }
        let run_id: Uuid = candidate.try_get("run_id")?;
        let node_id: String = candidate.try_get("node_id")?;
        let emoji: String = candidate.try_get("emoji")?;
        let decision = match emoji.as_str() {
            APPROVE => "approve",
            REJECT => "reject",
            _ => return Err(HumanApprovalWorkerError::InvalidDecision),
        };
        let subject: Value = candidate.try_get("subject")?;
        let subject_sha256: Vec<u8> = candidate.try_get("subject_sha256")?;
        let action_sha256: Option<Vec<u8>> = candidate.try_get("action_sha256")?;
        let provider_interaction_id: String = candidate.try_get("provider_interaction_id")?;
        let source_message_id: String = candidate.try_get("provider_message_id")?;
        sqlx::query(
            "INSERT INTO approval_attestations
                (id, run_id, node_id, repository, pull_request_number,
                 expected_head_sha, subject_sha256, policy_version,
                 human_identity_id, source_adapter, provider_subject,
                 provider_interaction_id, decision, decided_at, subject,
                 action_sha256, source_connection_id, source_tenant_id,
                 source_message_id, factory_id)
             SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9,
                    'discord', $10, $11, $12, received_at, $13, $14, $15, $16, $17, $19
             FROM provider_interactions WHERE factory_id = $19 AND id = $18",
        )
        .bind(Uuid::now_v7())
        .bind(run_id)
        .bind(&node_id)
        .bind(&repository)
        .bind(pull_request_number)
        .bind(&expected_head_sha)
        .bind(&subject_sha256)
        .bind(candidate.try_get::<String, _>("policy_version")?)
        .bind(human_identity_id)
        .bind(&provider_subject)
        .bind(&provider_interaction_id)
        .bind(decision)
        .bind(&subject)
        .bind(&action_sha256)
        .bind(&connection_id)
        .bind(&guild_id)
        .bind(&source_message_id)
        .bind(interaction_row_id)
        .bind(factory_id)
        .execute(&mut *transaction)
        .await?;
        let gate_status = if decision == "approve" {
            "satisfied"
        } else {
            "rejected"
        };
        let gate_changed = sqlx::query(
            "UPDATE human_approval_gates
             SET status = $3,
                 satisfied_at = CASE WHEN $3 = 'satisfied' THEN now() ELSE NULL END,
                 rejected_at = CASE WHEN $3 = 'rejected' THEN now() ELSE NULL END,
                 last_mismatch_reason = NULL
             WHERE factory_id = $4 AND run_id = $1 AND node_id = $2 AND status = 'waiting'",
        )
        .bind(run_id)
        .bind(&node_id)
        .bind(gate_status)
        .bind(factory_id)
        .execute(&mut *transaction)
        .await?;
        let node_status = if decision == "approve" {
            "succeeded"
        } else {
            "failed"
        };
        let node_changed = sqlx::query(
            "UPDATE node_executions SET status = $3, updated_at = now()
             WHERE factory_id = $4 AND run_id = $1 AND node_id = $2 AND status = 'awaiting_approval'",
        )
        .bind(run_id)
        .bind(&node_id)
        .bind(node_status)
        .bind(factory_id)
        .execute(&mut *transaction)
        .await?;
        let run_status = if decision == "approve" {
            "running"
        } else {
            "failed"
        };
        let run_changed = sqlx::query(
            "UPDATE workflow_runs
             SET status = $2, revision = revision + 1, updated_at = now()
             WHERE factory_id = $3 AND id = $1 AND status = 'awaiting_approval'",
        )
        .bind(run_id)
        .bind(run_status)
        .bind(factory_id)
        .execute(&mut *transaction)
        .await?;
        if gate_changed.rows_affected() != 1
            || node_changed.rows_affected() != 1
            || run_changed.rows_affected() != 1
        {
            return Err(HumanApprovalWorkerError::StateConflict);
        }
        sqlx::query(
            "UPDATE provider_interactions
             SET consumed_at = now(), outcome = $2 WHERE factory_id = $3 AND id = $1",
        )
        .bind(interaction_row_id)
        .bind(format!("decision_{decision}"))
        .bind(factory_id)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            "UPDATE discord_reaction_watches
             SET status = 'stopped', last_outcome = $2, updated_at = now()
             WHERE factory_id = $3 AND id = $1 AND status = 'active'",
        )
        .bind(candidate.try_get::<Uuid, _>("reaction_watch_id")?)
        .bind(format!("decision_{decision}"))
        .bind(factory_id)
        .execute(&mut *transaction)
        .await?;
        insert_event(
            &mut transaction,
            factory_id,
            RunId::from_uuid(run_id),
            if decision == "approve" {
                "human_approval.satisfied"
            } else {
                "human_approval.rejected"
            },
            &json!({
                "node_id": node_id,
                "subject_sha256": hex(&subject_sha256),
                "source": "discord",
                "decision": decision,
                "human_identity_id": human_identity_id,
                "provider_interaction_id": provider_interaction_id
            }),
        )
        .await?;
        if decision == "approve" {
            insert_event(
                &mut transaction,
                factory_id,
                RunId::from_uuid(run_id),
                "node.succeeded",
                &json!({"node_id": node_id, "approval_source": "discord"}),
            )
            .await?;
        }
        transaction.commit().await?;
        Ok(true)
    }

    async fn record_mismatch(
        &self,
        run_id: RunId,
        node_id: &str,
        reason: &str,
    ) -> Result<(), HumanApprovalWorkerError> {
        let factory_id = self.repository.factory_id().await?.into_uuid();
        sqlx::query(
            "UPDATE human_approval_gates SET last_mismatch_reason = $3
             WHERE factory_id = $4 AND run_id = $1 AND node_id = $2 AND status = 'waiting'",
        )
        .bind(run_id.into_uuid())
        .bind(node_id)
        .bind(reason)
        .bind(factory_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

fn advisory_lock_key(idempotency_key: &str) -> i64 {
    let digest = Sha256::digest(idempotency_key.as_bytes());
    i64::from_be_bytes(
        digest[..8]
            .try_into()
            .expect("digest prefix has eight bytes"),
    )
}

#[allow(clippy::too_many_arguments)]
fn approval_message(
    run_id: Uuid,
    node_id: &str,
    policy: &str,
    action_sha256: &str,
    subject_sha256: &str,
    repository: Option<&str>,
    pull_request_number: Option<i64>,
    expected_head_sha: Option<&str>,
) -> String {
    let mut message = format!(
        "Human approval requested\nRun: {run_id}\nNode: {node_id}\nPolicy: {policy}\nAction SHA-256: {action_sha256}\nSubject SHA-256: {subject_sha256}"
    );
    if let (Some(repository), Some(number), Some(head)) =
        (repository, pull_request_number, expected_head_sha)
    {
        message.push_str(&format!(
            "\nPull request: {repository}#{number}\nExpected head: {head}"
        ));
    }
    message.push_str("\nReact ✅ to approve this exact subject or ❌ to reject it.");
    message
}

async fn mark_mismatch(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    factory_id: Uuid,
    interaction_id: Uuid,
    run_id: Uuid,
    node_id: String,
    reason: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE provider_interactions
         SET consumed_at = now(), outcome = $2 WHERE factory_id = $3 AND id = $1",
    )
    .bind(interaction_id)
    .bind(reason)
    .bind(factory_id)
    .execute(&mut **transaction)
    .await?;
    sqlx::query(
        "UPDATE human_approval_gates SET last_mismatch_reason = $3
         WHERE factory_id = $4 AND run_id = $1 AND node_id = $2 AND status = 'waiting'",
    )
    .bind(run_id)
    .bind(node_id)
    .bind(reason)
    .bind(factory_id)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

async fn insert_event(
    transaction: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    factory_id: Uuid,
    run_id: RunId,
    kind: &str,
    payload: &Value,
) -> Result<(), sqlx::Error> {
    let sequence: i64 = sqlx::query_scalar(
        "UPDATE workflow_runs
         SET next_event_sequence = GREATEST(
                 next_event_sequence,
                 (SELECT COALESCE(MAX(sequence), 0) + 1
                  FROM run_events WHERE factory_id = $1 AND run_id = $2)
             ) + 1
         WHERE factory_id = $1 AND id = $2
         RETURNING next_event_sequence - 1",
    )
    .bind(factory_id)
    .bind(run_id.into_uuid())
    .fetch_one(&mut **transaction)
    .await?;
    sqlx::query(
        "INSERT INTO run_events (run_id, sequence, kind, payload, factory_id)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(run_id.into_uuid())
    .bind(sequence)
    .bind(kind)
    .bind(payload)
    .bind(factory_id)
    .execute(&mut **transaction)
    .await?;
    Ok(())
}

fn parse_digest(value: &str) -> Result<[u8; 32], HumanApprovalWorkerError> {
    if value.len() != 64 {
        return Err(HumanApprovalWorkerError::InvalidDigest);
    }
    let mut digest = [0_u8; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)
            .map_err(|_| HumanApprovalWorkerError::InvalidDigest)?;
    }
    Ok(digest)
}

fn hex(value: &[u8]) -> String {
    value.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Debug, Error)]
pub enum HumanApprovalWorkerError {
    #[error("human approval persistence failed")]
    Database(#[from] sqlx::Error),
    #[error("human approval storage operation failed")]
    Storage(#[from] StoreError),
    #[error("GitHub approval observation failed")]
    Github(#[from] GithubOutputError),
    #[error("Discord approval operation failed")]
    Discord(#[from] autofactum_discord_adapter::DiscordError),
    #[error("Discord trust operation failed")]
    Trust(#[from] autofactum_discord_adapter::TrustError),
    #[error("workflow contract failed")]
    Workflow(#[from] autofactum_workflow_schema::WorkflowContractError),
    #[error("registered node contract failed")]
    NodeContract(#[from] autofactum_workflow_schema::NodeContractError),
    #[error("human approval encoding failed")]
    Json(#[from] serde_json::Error),
    #[error("human approval action digest is invalid")]
    InvalidDigest,
    #[error("stored human approval digest is invalid")]
    InvalidStoredDigest,
    #[error("Discord approval scope is missing")]
    MissingDiscordScope,
    #[error("only one terminal human approval is supported")]
    UnsupportedApprovalCount,
    #[error("persisted human approval subject conflicts")]
    SubjectConflict,
    #[error("human approval state transition conflicted")]
    StateConflict,
    #[error("Discord approval delivery conflicted")]
    DeliveryConflict,
    #[error("Discord approval delivery receipt is missing")]
    MissingDeliveryReceipt,
    #[error("Discord approval watch conflicted")]
    WatchConflict,
    #[error("Discord approval delivery outcome is uncertain")]
    UnresolvedDelivery,
    #[error("Discord approval decision is invalid")]
    InvalidDecision,
    #[error("pull request identity is invalid")]
    InvalidPullRequest,
}

impl HumanApprovalWorkerError {
    pub fn safe_message(&self) -> &'static str {
        match self {
            Self::Database(_) | Self::Storage(_) => "human approval persistence failed",
            Self::Github(_) => "GitHub approval observation failed",
            Self::Discord(_) | Self::Trust(_) => "Discord approval operation failed",
            Self::Workflow(_) | Self::NodeContract(_) | Self::Json(_) => {
                "human approval configuration is invalid"
            }
            Self::InvalidDigest | Self::InvalidStoredDigest => "human approval digest is invalid",
            Self::MissingDiscordScope => "Discord approval scope is missing",
            Self::UnsupportedApprovalCount => "approval count is unsupported",
            Self::SubjectConflict => "human approval subject conflicted",
            Self::StateConflict => "human approval state conflicted",
            Self::DeliveryConflict | Self::MissingDeliveryReceipt => {
                "Discord approval delivery conflicted"
            }
            Self::WatchConflict => "Discord approval watch conflicted",
            Self::UnresolvedDelivery => "Discord approval delivery outcome is uncertain",
            Self::InvalidDecision => "Discord approval decision is invalid",
            Self::InvalidPullRequest => "pull request identity is invalid",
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

    use autofactum_discord_adapter::{
        ConfigureDiscordConnection, DiscordCredential, DiscordReactionUser, MessageReceipt,
        ReactionPollOutcome, VerifiedDiscordApplication, VerifiedDiscordHuman,
    };
    use autofactum_domain::{BlueprintVersionId, RunStatus};
    use autofactum_github_adapter::{GithubToken, PullRequestApprovalObservation};
    use autofactum_storage::{NewBlueprintVersion, NewRun};
    use autofactum_workflow_schema::WorkflowSource;

    use super::*;

    #[derive(Clone)]
    struct TestDiscord {
        sends: Arc<AtomicUsize>,
        decision_emoji: &'static str,
    }

    impl DiscordControlPort for TestDiscord {
        async fn verify_credential(
            &self,
            _: &DiscordCredential,
        ) -> Result<VerifiedDiscordApplication, autofactum_discord_adapter::DiscordError> {
            Ok(VerifiedDiscordApplication {
                application_id: "42".into(),
                public_key: [7; 32],
            })
        }

        async fn verify_destination(
            &self,
            _: &DiscordCredential,
            _: &MessageDestination,
        ) -> Result<(), autofactum_discord_adapter::DiscordError> {
            Ok(())
        }
    }

    impl MessageDeliveryPort for TestDiscord {
        async fn send_message(
            &self,
            _: &DiscordCredential,
            _: &SendMessageRequest,
        ) -> Result<MessageReceipt, autofactum_discord_adapter::DiscordError> {
            let sequence = self.sends.fetch_add(1, Ordering::SeqCst) + 1;
            Ok(MessageReceipt {
                provider: "discord",
                provider_message_id: (1000 + sequence).to_string(),
            })
        }
    }

    impl DiscordReactionPort for TestDiscord {
        async fn verify_human(
            &self,
            _: &DiscordCredential,
            _: &str,
            user_id: &str,
        ) -> Result<VerifiedDiscordHuman, autofactum_discord_adapter::TrustError> {
            Ok(VerifiedDiscordHuman {
                user_id: user_id.into(),
                provenance: "discord.guild-member.v10",
            })
        }

        async fn verify_message(
            &self,
            _: &DiscordCredential,
            _: &str,
            _: &str,
        ) -> Result<(), autofactum_discord_adapter::TrustError> {
            Ok(())
        }

        async fn seed_decision_reactions(
            &self,
            _: &DiscordCredential,
            _: &str,
            _: &str,
        ) -> Result<(), autofactum_discord_adapter::TrustError> {
            Ok(())
        }

        async fn reaction_users(
            &self,
            _: &DiscordCredential,
            _: &str,
            _: &str,
            emoji: &str,
        ) -> Result<Vec<DiscordReactionUser>, autofactum_discord_adapter::TrustError> {
            Ok(if emoji == self.decision_emoji {
                vec![DiscordReactionUser {
                    user_id: "123".into(),
                    bot: false,
                    system: false,
                }]
            } else {
                Vec::new()
            })
        }
    }

    #[derive(Clone)]
    struct TestGithub {
        author_login: String,
        author_account_type: String,
        satisfied: bool,
        reason: String,
    }

    impl TestGithub {
        fn bot_author() -> Self {
            Self {
                author_login: "autofactum[bot]".into(),
                author_account_type: "Bot".into(),
                satisfied: true,
                reason: "approved".into(),
            }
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
            Ok(PullRequestApprovalObservation {
                current_head_sha: expected_head_sha.into(),
                author_login: self.author_login.clone(),
                author_account_type: self.author_account_type.clone(),
                state: "open".into(),
                draft: false,
                approvals: 0,
                changes_requested: false,
                checks_passed: true,
                satisfied: self.satisfied,
                reason: self.reason.clone(),
            })
        }
    }

    #[derive(Clone)]
    struct TestCredentials;

    impl GithubCredentialProvider for TestCredentials {
        async fn resolve(&self, _: &str) -> Result<GithubToken, GithubOutputError> {
            Ok(GithubToken::new("runtime-test-token".into()))
        }
    }

    fn bundle() -> WorkflowBundle {
        WorkflowBundle::parse(
            &format!(
                r#"
apiVersion: autofactum.dev/v1alpha1
kind: Workflow
metadata: {{name: approval-test}}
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
"#,
                "ab".repeat(32),
                "cd".repeat(20)
            ),
            BTreeMap::new(),
            WorkflowSource {
                repository: "example/workflows".into(),
                commit: "c".repeat(40),
                path: "workflows/approval.yaml".into(),
            },
        )
        .unwrap()
    }

    async fn create_running_gate_run(
        repository: &PgRunRepository,
        bundle: &WorkflowBundle,
    ) -> RunId {
        let blueprint_id = BlueprintVersionId::new();
        let run_id = RunId::new();
        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: blueprint_id,
                name: "approval-test".into(),
                version: format!("{}-{}", bundle.source.commit, run_id.into_uuid()),
                definition: serde_json::to_value(bundle).unwrap(),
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
            .initialize_nodes(run_id, &["approve".into()])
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
        run_id
    }

    struct PreparedGate {
        repository: PgRunRepository,
        pool: PgPool,
        directory: tempfile::TempDir,
        discord: TestDiscord,
        reactions: DiscordReactionService<TestDiscord>,
        github: TestGithub,
        run_id: RunId,
        human_id: Uuid,
    }

    impl PreparedGate {
        fn worker(&self) -> HumanApprovalWorker<TestDiscord, TestGithub, TestCredentials> {
            HumanApprovalWorker::new(
                self.repository.clone(),
                self.pool.clone(),
                self.discord.clone(),
                self.directory.path().into(),
                self.github.clone(),
                TestCredentials,
            )
        }
    }

    async fn prepare_gate(pool: PgPool, github: TestGithub, emoji: &'static str) -> PreparedGate {
        let repository = PgRunRepository::new(pool.clone());
        let run_id = create_running_gate_run(&repository, &bundle()).await;
        let directory = tempfile::tempdir().unwrap();
        let discord = TestDiscord {
            sends: Arc::new(AtomicUsize::new(0)),
            decision_emoji: emoji,
        };
        DiscordConnectionService::new(pool.clone(), discord.clone(), directory.path().into())
            .configure(
                "production",
                ConfigureDiscordConnection {
                    bot_token: "generated-at-runtime".into(),
                    destinations: vec![MessageDestination {
                        guild_id: "456".into(),
                        channel_id: "789".into(),
                        thread_id: None,
                    }],
                },
            )
            .await
            .unwrap();
        let reactions =
            DiscordReactionService::new(pool.clone(), discord.clone(), directory.path().into());
        let human_id = reactions.create_human("Operator").await.unwrap();
        reactions
            .link(human_id, "production", "456", "123")
            .await
            .unwrap();
        let prepared = PreparedGate {
            repository,
            pool,
            directory,
            discord,
            reactions,
            github,
            run_id,
            human_id,
        };
        let worker = prepared.worker();
        assert_eq!(
            worker.tick().await.unwrap(),
            HumanApprovalTickOutcome::Advanced
        );
        assert_eq!(
            worker.tick().await.unwrap(),
            HumanApprovalTickOutcome::Advanced
        );
        assert_eq!(
            worker.tick().await.unwrap(),
            HumanApprovalTickOutcome::Advanced
        );
        prepared
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn discord_adapters_reuse_the_startup_factory_binding(pool: PgPool) {
        let factory_id = autofactum_storage::resolve_enabled_default_factory(&pool)
            .await
            .unwrap();
        let repository = PgRunRepository::new_for_factory(pool.clone(), factory_id);
        let directory = tempfile::tempdir().unwrap();
        let discord = TestDiscord {
            sends: Arc::new(AtomicUsize::new(0)),
            decision_emoji: APPROVE,
        };
        DiscordConnectionService::new_with_repository(
            pool.clone(),
            discord.clone(),
            directory.path().into(),
            repository.clone(),
        )
        .configure(
            "production",
            ConfigureDiscordConnection {
                bot_token: "generated-at-runtime".into(),
                destinations: vec![MessageDestination {
                    guild_id: "456".into(),
                    channel_id: "789".into(),
                    thread_id: None,
                }],
            },
        )
        .await
        .unwrap();
        let worker = HumanApprovalWorker::new(
            repository,
            pool.clone(),
            discord,
            directory.path().into(),
            TestGithub::bot_author(),
            TestCredentials,
        );

        sqlx::query("UPDATE factories SET is_default=false,enabled=false WHERE id=$1")
            .bind(factory_id.into_uuid())
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO factories(id,slug,display_name,is_default,enabled)
             VALUES($1,'replacement-default','Replacement Default',true,true)",
        )
        .bind(Uuid::now_v7())
        .execute(&pool)
        .await
        .unwrap();

        let settings = worker.connections.settings("production").await.unwrap();
        assert_eq!(settings.application_id.as_deref(), Some("42"));
        worker
            .reactions
            .create_watch(
                "production",
                MessageDestination {
                    guild_id: "456".into(),
                    channel_id: "789".into(),
                    thread_id: None,
                },
                "1001",
            )
            .await
            .unwrap();
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn disabled_factory_gate_is_not_selected_for_delivery(pool: PgPool) {
        let foreign_factory = Uuid::now_v7();
        let blueprint = Uuid::now_v7();
        let run = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO factories(id,slug,display_name,is_default,enabled)
             VALUES($1,'foreign-fixture','Foreign Fixture',false,false)",
        )
        .bind(foreign_factory)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO blueprint_versions
                (id,name,version,definition,content_sha256,factory_id)
             VALUES($1,'foreign-approval','one','{}',$2,$3)",
        )
        .bind(blueprint)
        .bind([21_u8; 32].as_slice())
        .bind(foreign_factory)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO workflow_runs
                (id,blueprint_version_id,status,input,input_sha256,factory_id)
             VALUES($1,$2,'awaiting_approval','{}',$3,$4)",
        )
        .bind(run)
        .bind(blueprint)
        .bind([22_u8; 32].as_slice())
        .bind(foreign_factory)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO node_executions(run_id,node_id,status,factory_id)
             VALUES($1,'approve','awaiting_approval',$2)",
        )
        .bind(run)
        .bind(foreign_factory)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO discord_connection_lifecycle
                (connection_id,status,factory_id)
             VALUES('foreign-discord','ready',$1)",
        )
        .bind(foreign_factory)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO human_approval_gates
                (run_id,node_id,contract_version,policy_version,subject,
                 subject_sha256,action_sha256,status,discord_connection_id,
                 discord_guild_id,discord_channel_id,discord_thread_id,factory_id)
             VALUES($1,'approve','autofactum.dev/v1alpha1','operator/v1','{}',
                    $2,$3,'waiting','foreign-discord','456','789','',$4)",
        )
        .bind(run)
        .bind([23_u8; 32].as_slice())
        .bind([24_u8; 32].as_slice())
        .bind(foreign_factory)
        .execute(&pool)
        .await
        .unwrap();

        let repository = PgRunRepository::new(pool.clone());
        let directory = tempfile::tempdir().unwrap();
        let sends = Arc::new(AtomicUsize::new(0));
        let worker = HumanApprovalWorker::new(
            repository,
            pool.clone(),
            TestDiscord {
                sends: sends.clone(),
                decision_emoji: APPROVE,
            },
            directory.path().into(),
            TestGithub::bot_author(),
            TestCredentials,
        );

        assert!(!worker.deliver_one_request().await.unwrap());
        assert_eq!(sends.load(Ordering::SeqCst), 0);
        let mismatch: Option<String> = sqlx::query_scalar(
            "SELECT last_mismatch_reason FROM human_approval_gates
             WHERE factory_id=$1 AND run_id=$2 AND node_id='approve'",
        )
        .bind(foreign_factory)
        .bind(run)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(mismatch.is_none());
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn quarantined_backlog_does_not_block_healthy_delivery_watch_or_decision(pool: PgPool) {
        let repository = PgRunRepository::new(pool.clone());
        let healthy_run = create_running_gate_run(&repository, &bundle()).await;
        let directory = tempfile::tempdir().unwrap();
        let sends = Arc::new(AtomicUsize::new(0));
        let discord = TestDiscord {
            sends: sends.clone(),
            decision_emoji: APPROVE,
        };
        DiscordConnectionService::new(pool.clone(), discord.clone(), directory.path().into())
            .configure(
                "production",
                ConfigureDiscordConnection {
                    bot_token: "generated-at-runtime".into(),
                    destinations: vec![MessageDestination {
                        guild_id: "456".into(),
                        channel_id: "789".into(),
                        thread_id: None,
                    }],
                },
            )
            .await
            .unwrap();
        let reactions =
            DiscordReactionService::new(pool.clone(), discord.clone(), directory.path().into());
        let human = reactions.create_human("Operator").await.unwrap();
        reactions
            .link(human, "production", "456", "123")
            .await
            .unwrap();
        let worker = HumanApprovalWorker::new(
            repository.clone(),
            pool.clone(),
            discord,
            directory.path().into(),
            TestGithub::bot_author(),
            TestCredentials,
        );
        assert!(worker.create_one_gate().await.unwrap());

        let factory_id = repository.factory_id().await.unwrap().into_uuid();
        sqlx::query(
            "INSERT INTO discord_connection_lifecycle
                (connection_id,status,quarantine_reason,factory_id)
             VALUES('legacy:bot','invalid','legacy_identifier_format',$1)",
        )
        .bind(factory_id)
        .execute(&pool)
        .await
        .unwrap();
        let quarantined_run = create_running_gate_run(&repository, &bundle()).await;
        sqlx::query(
            "INSERT INTO human_approval_gates
                (run_id,node_id,contract_version,policy_version,subject,subject_sha256,
                 action_sha256,repository,pull_request_number,expected_head_sha,
                 discord_connection_id,discord_guild_id,discord_channel_id,
                 discord_thread_id,status,created_at,factory_id)
             SELECT $1,node_id,contract_version,policy_version,subject,subject_sha256,
                    action_sha256,repository,pull_request_number,expected_head_sha,
                    'legacy:bot',discord_guild_id,discord_channel_id,discord_thread_id,
                    'waiting',created_at - interval '1 day',factory_id
               FROM human_approval_gates
              WHERE factory_id=$2 AND run_id=$3 AND node_id='approve'",
        )
        .bind(quarantined_run.into_uuid())
        .bind(factory_id)
        .bind(healthy_run.into_uuid())
        .execute(&pool)
        .await
        .unwrap();

        assert!(worker.deliver_one_request().await.unwrap());
        assert_eq!(sends.load(Ordering::SeqCst), 1);
        let healthy_delivery: Uuid = sqlx::query_scalar(
            "SELECT delivery_id FROM human_approval_gates
             WHERE factory_id=$1 AND run_id=$2 AND node_id='approve'",
        )
        .bind(factory_id)
        .bind(healthy_run.into_uuid())
        .fetch_one(&pool)
        .await
        .unwrap();
        let quarantined_delivery = Uuid::now_v7();
        sqlx::query(
            r#"INSERT INTO provider_deliveries
                (id,run_id,node_id,provider,connection_id,idempotency_key,destination,
                 request_sha256,provider_message_id,status,created_at,factory_id)
             VALUES($1,$2,'approve','discord','legacy:bot','quarantined-delivery',
                    '{"guild_id":"456","channel_id":"789","thread_id":null}',
                    $3,'900','succeeded',now()-interval '1 day',$4)"#,
        )
        .bind(quarantined_delivery)
        .bind(quarantined_run.into_uuid())
        .bind([31_u8; 32].as_slice())
        .bind(factory_id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE human_approval_gates SET delivery_id=$1
             WHERE factory_id=$2 AND run_id=$3 AND node_id='approve'",
        )
        .bind(quarantined_delivery)
        .bind(factory_id)
        .bind(quarantined_run.into_uuid())
        .execute(&pool)
        .await
        .unwrap();

        assert!(worker.ensure_one_watch().await.unwrap());
        let healthy_watch: Uuid = sqlx::query_scalar(
            "SELECT reaction_watch_id FROM human_approval_gates
             WHERE factory_id=$1 AND run_id=$2 AND node_id='approve'",
        )
        .bind(factory_id)
        .bind(healthy_run.into_uuid())
        .fetch_one(&pool)
        .await
        .unwrap();
        let quarantined_watch = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO discord_reaction_watches
                (id,connection_id,guild_id,channel_id,thread_id,provider_message_id,
                 status,gate_run_id,gate_node_id,delivery_id,created_at,updated_at,factory_id)
             VALUES($1,'legacy:bot','456','789','','900','active',$2,'approve',$3,
                    now()-interval '1 day',now()-interval '1 day',$4)",
        )
        .bind(quarantined_watch)
        .bind(quarantined_run.into_uuid())
        .bind(quarantined_delivery)
        .bind(factory_id)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE human_approval_gates SET reaction_watch_id=$1
             WHERE factory_id=$2 AND run_id=$3 AND node_id='approve'",
        )
        .bind(quarantined_watch)
        .bind(factory_id)
        .bind(quarantined_run.into_uuid())
        .execute(&pool)
        .await
        .unwrap();

        let quarantined_interaction = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO provider_interactions
                (id,provider,connection_id,provider_interaction_id,provider_message_id,
                 guild_id,channel_id,thread_id,provider_subject,kind,received_at,
                 emoji,human_identity_id,trusted,factory_id)
             VALUES($1,'discord','legacy:bot','quarantined-reaction','900','456','789',
                    NULL,'123','reaction',now()-interval '1 day','✅',$2,true,$3)",
        )
        .bind(quarantined_interaction)
        .bind(human)
        .bind(factory_id)
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(
            reactions.poll_once().await.unwrap(),
            ReactionPollOutcome::Advanced
        );
        let quarantined_watch_untouched: bool = sqlx::query_scalar(
            "SELECT last_outcome IS NULL AND updated_at < now() - interval '12 hours'
             FROM discord_reaction_watches WHERE factory_id=$1 AND id=$2",
        )
        .bind(factory_id)
        .bind(quarantined_watch)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(quarantined_watch_untouched);

        assert!(worker.consume_one_decision().await.unwrap());
        let states: Vec<(Uuid, String, Option<Uuid>, Option<Uuid>)> = sqlx::query_as(
            "SELECT run_id,status,delivery_id,reaction_watch_id
               FROM human_approval_gates
              WHERE factory_id=$1 AND run_id IN ($2,$3)
              ORDER BY run_id",
        )
        .bind(factory_id)
        .bind(healthy_run.into_uuid())
        .bind(quarantined_run.into_uuid())
        .fetch_all(&pool)
        .await
        .unwrap();
        let healthy = states
            .iter()
            .find(|state| state.0 == healthy_run.into_uuid())
            .unwrap();
        assert_eq!(healthy.1, "satisfied");
        assert_eq!(healthy.2, Some(healthy_delivery));
        assert_eq!(healthy.3, Some(healthy_watch));
        let quarantined = states
            .iter()
            .find(|state| state.0 == quarantined_run.into_uuid())
            .unwrap();
        assert_eq!(quarantined.1, "waiting");
        assert_eq!(quarantined.2, Some(quarantined_delivery));
        assert_eq!(quarantined.3, Some(quarantined_watch));
        let consumed: bool = sqlx::query_scalar(
            "SELECT consumed_at IS NOT NULL FROM provider_interactions
             WHERE factory_id=$1 AND id=$2",
        )
        .bind(factory_id)
        .bind(quarantined_interaction)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!consumed);
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn trusted_discord_gate_resumes_once_across_restart(pool: PgPool) {
        let repository = PgRunRepository::new(pool.clone());
        let bundle = bundle();
        let run_id = create_running_gate_run(&repository, &bundle).await;

        let directory = tempfile::tempdir().unwrap();
        let sends = Arc::new(AtomicUsize::new(0));
        let discord = TestDiscord {
            sends: sends.clone(),
            decision_emoji: APPROVE,
        };
        DiscordConnectionService::new(pool.clone(), discord.clone(), directory.path().into())
            .configure(
                "production",
                ConfigureDiscordConnection {
                    bot_token: "generated-at-runtime".into(),
                    destinations: vec![MessageDestination {
                        guild_id: "456".into(),
                        channel_id: "789".into(),
                        thread_id: None,
                    }],
                },
            )
            .await
            .unwrap();
        let reactions =
            DiscordReactionService::new(pool.clone(), discord.clone(), directory.path().into());
        let human = reactions.create_human("Operator").await.unwrap();
        reactions
            .link(human, "production", "456", "123")
            .await
            .unwrap();
        let worker = HumanApprovalWorker::new(
            repository.clone(),
            pool.clone(),
            discord.clone(),
            directory.path().into(),
            TestGithub::bot_author(),
            TestCredentials,
        );

        assert_eq!(
            worker.tick().await.unwrap(),
            HumanApprovalTickOutcome::Advanced
        );
        assert_eq!(
            worker.tick().await.unwrap(),
            HumanApprovalTickOutcome::Advanced
        );
        assert_eq!(
            worker.tick().await.unwrap(),
            HumanApprovalTickOutcome::Advanced
        );
        assert_eq!(sends.load(Ordering::SeqCst), 1);
        assert_eq!(
            reactions.poll_once().await.unwrap(),
            ReactionPollOutcome::Advanced
        );

        let restarted = HumanApprovalWorker::new(
            repository.clone(),
            pool.clone(),
            discord,
            directory.path().into(),
            TestGithub::bot_author(),
            TestCredentials,
        );
        assert_eq!(
            restarted.tick().await.unwrap(),
            HumanApprovalTickOutcome::Advanced
        );
        assert_eq!(
            restarted.tick().await.unwrap(),
            HumanApprovalTickOutcome::Idle
        );
        assert_eq!(sends.load(Ordering::SeqCst), 1);
        assert_eq!(
            repository.load_run(run_id).await.unwrap().status,
            RunStatus::Running
        );
        assert_eq!(
            repository.load_node_executions(run_id).await.unwrap()[0].status,
            NodeExecutionStatus::Succeeded
        );
        let attestations: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM approval_attestations WHERE run_id = $1 AND node_id = 'approve'",
        )
        .bind(run_id.into_uuid())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(attestations, 1);
        let events = repository.load_events(run_id).await.unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "human_approval.satisfied")
                .count(),
            1
        );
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
    async fn stale_head_leaves_gate_waiting_without_attestation(pool: PgPool) {
        let prepared = prepare_gate(
            pool,
            TestGithub {
                author_login: "autofactum[bot]".into(),
                author_account_type: "Bot".into(),
                satisfied: false,
                reason: "head_sha_mismatch".into(),
            },
            APPROVE,
        )
        .await;
        assert_eq!(
            prepared.reactions.poll_once().await.unwrap(),
            ReactionPollOutcome::Advanced
        );
        assert_eq!(
            prepared.worker().tick().await.unwrap(),
            HumanApprovalTickOutcome::Advanced
        );
        assert_eq!(
            prepared
                .repository
                .load_run(prepared.run_id)
                .await
                .unwrap()
                .status,
            RunStatus::AwaitingApproval
        );
        let mismatch: Option<String> = sqlx::query_scalar(
            "SELECT last_mismatch_reason FROM human_approval_gates
             WHERE run_id = $1 AND node_id = 'approve'",
        )
        .bind(prepared.run_id.into_uuid())
        .fetch_one(&prepared.pool)
        .await
        .unwrap();
        assert_eq!(mismatch.as_deref(), Some("head_sha_mismatch"));
        let attestations: i64 =
            sqlx::query_scalar("SELECT count(*) FROM approval_attestations WHERE run_id = $1")
                .bind(prepared.run_id.into_uuid())
                .fetch_one(&prepared.pool)
                .await
                .unwrap();
        assert_eq!(attestations, 0);
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn verified_pull_request_author_cannot_self_approve(pool: PgPool) {
        let prepared = prepare_gate(
            pool,
            TestGithub {
                author_login: "human-author".into(),
                author_account_type: "User".into(),
                satisfied: true,
                reason: "approved".into(),
            },
            APPROVE,
        )
        .await;
        sqlx::query(
            "INSERT INTO provider_identity_links
                (provider, provider_subject, human_identity_id, connection_id, guild_id,
                 lifecycle_state, verification_provenance, verified_at)
             VALUES ('github', 'human-author', $1, 'github-app', '1',
                     'active', 'github.user.v1', now())",
        )
        .bind(prepared.human_id)
        .execute(&prepared.pool)
        .await
        .unwrap();
        assert_eq!(
            prepared.reactions.poll_once().await.unwrap(),
            ReactionPollOutcome::Advanced
        );
        assert_eq!(
            prepared.worker().tick().await.unwrap(),
            HumanApprovalTickOutcome::Advanced
        );
        let mismatch: Option<String> = sqlx::query_scalar(
            "SELECT last_mismatch_reason FROM human_approval_gates
             WHERE run_id = $1 AND node_id = 'approve'",
        )
        .bind(prepared.run_id.into_uuid())
        .fetch_one(&prepared.pool)
        .await
        .unwrap();
        assert_eq!(mismatch.as_deref(), Some("pull_request_author"));
        assert_eq!(
            prepared
                .repository
                .load_run(prepared.run_id)
                .await
                .unwrap()
                .status,
            RunStatus::AwaitingApproval
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn trusted_rejection_fails_gate_and_run_once(pool: PgPool) {
        let prepared = prepare_gate(pool, TestGithub::bot_author(), REJECT).await;
        assert_eq!(
            prepared.reactions.poll_once().await.unwrap(),
            ReactionPollOutcome::Advanced
        );
        assert_eq!(
            prepared.worker().tick().await.unwrap(),
            HumanApprovalTickOutcome::Advanced
        );
        assert_eq!(
            prepared
                .repository
                .load_run(prepared.run_id)
                .await
                .unwrap()
                .status,
            RunStatus::Failed
        );
        assert_eq!(
            prepared
                .repository
                .load_node_executions(prepared.run_id)
                .await
                .unwrap()[0]
                .status,
            NodeExecutionStatus::Failed
        );
        let decision: String = sqlx::query_scalar(
            "SELECT decision FROM approval_attestations
             WHERE run_id = $1 AND node_id = 'approve'",
        )
        .bind(prepared.run_id.into_uuid())
        .fetch_one(&prepared.pool)
        .await
        .unwrap();
        assert_eq!(decision, "reject");
        assert_eq!(
            prepared.worker().tick().await.unwrap(),
            HumanApprovalTickOutcome::Idle
        );
    }

    #[test]
    fn message_contains_only_exact_non_secret_subject_fields() {
        let message = approval_message(
            Uuid::nil(),
            "approve-release",
            "release/v2",
            &"a".repeat(64),
            &"b".repeat(64),
            Some("example/project"),
            Some(42),
            Some(&"c".repeat(40)),
        );
        assert!(message.contains("approve-release"));
        assert!(message.contains("example/project#42"));
        assert!(message.contains(APPROVE));
        assert!(message.contains(REJECT));
        assert!(!message.to_ascii_lowercase().contains("authorization"));
        assert!(!message.to_ascii_lowercase().contains("token"));
    }

    #[test]
    fn digest_parser_requires_exact_sha256() {
        assert_eq!(parse_digest(&"ab".repeat(32)).unwrap(), [0xab; 32]);
        assert!(parse_digest("abc").is_err());
        assert!(parse_digest(&"zz".repeat(32)).is_err());
    }
}
