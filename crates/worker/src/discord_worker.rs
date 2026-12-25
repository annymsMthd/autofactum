use std::{collections::HashMap, path::PathBuf};

use autofactum_discord_adapter::{
    DiscordConnectionService, DiscordControlPort, DiscordError, MessageDeliveryPort,
    MessageDestination, MessageReceipt, SendMessageRequest,
};
use autofactum_domain::{RunId, RunStatus};
use autofactum_storage::{NodeExecutionStatus, PgRunRepository, StoreError};
use autofactum_workflow_schema::{DiscordMessageConfig, WorkflowBundle, validate_registered_node};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Row, pool::PoolConnection};
use thiserror::Error;
use uuid::Uuid;

const PROVIDER: &str = "discord";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscordTickOutcome {
    NotCandidate,
    Advanced,
    Busy,
}

pub struct DiscordWorker<D> {
    repository: PgRunRepository,
    pool: PgPool,
    connections: DiscordConnectionService<D>,
    delivery: D,
}

impl<D> DiscordWorker<D>
where
    D: Clone + DiscordControlPort + MessageDeliveryPort,
{
    pub fn new(
        repository: PgRunRepository,
        pool: PgPool,
        delivery: D,
        secret_directory: PathBuf,
    ) -> Self {
        Self {
            repository: repository.clone(),
            pool: pool.clone(),
            connections: DiscordConnectionService::new_with_repository(
                pool,
                delivery.clone(),
                secret_directory,
                repository,
            ),
            delivery,
        }
    }

    pub async fn tick(&self) -> Result<DiscordTickOutcome, DiscordWorkerError> {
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
                continue;
            };
            if node.machine != "discord.message" {
                return Ok(DiscordTickOutcome::NotCandidate);
            }

            let existing = by_id[node.id.as_str()];
            let execution = if existing.status == NodeExecutionStatus::Pending {
                self.repository.claim_node(run.id, &node.id).await?
            } else {
                (*existing).clone()
            };
            let resolved = bundle.resolve_with(node, &run.input, &outputs)?;
            let schema_sha256 = bundle.output_schema_digest(node)?;
            let sample = json!({"provider":"discord","providerMessageId":"1"});
            if bundle.validate_output(node, &sample).is_err() {
                self.fail_delivery(run.id, &node.id, None, "output_contract_invalid", false)
                    .await?;
                return Err(DiscordWorkerError::OutputContract);
            }

            let outcome = self
                .execute(
                    run.id,
                    &node.id,
                    execution.attempt,
                    &resolved,
                    &schema_sha256,
                )
                .await?;
            return Ok(match outcome {
                ExecuteOutcome::Completed => DiscordTickOutcome::Advanced,
                ExecuteOutcome::Busy => DiscordTickOutcome::Busy,
            });
        }
        Ok(DiscordTickOutcome::NotCandidate)
    }

    async fn execute(
        &self,
        run_id: RunId,
        node_id: &str,
        attempt: i32,
        resolved: &Value,
        output_schema_sha256: &[u8; 32],
    ) -> Result<ExecuteOutcome, DiscordWorkerError> {
        let config = match validate_registered_node("discord.message", resolved).and_then(|()| {
            serde_json::from_value::<DiscordMessageConfig>(resolved.clone()).map_err(|error| {
                autofactum_workflow_schema::NodeContractError::InvalidJson(error.to_string())
            })
        }) {
            Ok(config) => config,
            Err(_) => {
                self.fail_delivery(run_id, node_id, None, "invalid_configuration", false)
                    .await?;
                return Err(DiscordWorkerError::InvalidConfiguration);
            }
        };
        let destination = MessageDestination {
            guild_id: config.guild_id.clone(),
            channel_id: config.channel_id.clone(),
            thread_id: config.thread_id.clone(),
        };
        let credential = match self.connections.credential(&config.connection).await {
            Ok(credential) => credential,
            Err(_) => {
                self.fail_delivery(run_id, node_id, None, "connection_unavailable", false)
                    .await?;
                return Err(DiscordWorkerError::ConnectionUnavailable);
            }
        };
        match self
            .connections
            .destination_allowed(&config.connection, &destination)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                self.fail_delivery(run_id, node_id, None, "destination_not_allowed", false)
                    .await?;
                return Err(DiscordWorkerError::DestinationNotAllowed);
            }
            Err(_) => {
                self.fail_delivery(
                    run_id,
                    node_id,
                    None,
                    "destination_validation_failed",
                    false,
                )
                .await?;
                return Err(DiscordWorkerError::DestinationNotAllowed);
            }
        }

        let idempotency_key = format!("discord:{}:{node_id}:{attempt}", run_id.into_uuid());
        let digest = canonical_request_digest(&config)?;
        let mut connection = self.pool.acquire().await?;
        let lock_key = advisory_lock_key(&idempotency_key);
        let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(lock_key)
            .fetch_one(&mut *connection)
            .await?;
        if !acquired {
            return Ok(ExecuteOutcome::Busy);
        }

        let result = self
            .execute_locked(
                &mut connection,
                run_id,
                node_id,
                &config,
                destination,
                credential,
                &idempotency_key,
                &digest,
                output_schema_sha256,
            )
            .await;
        let _: bool = sqlx::query_scalar("SELECT pg_advisory_unlock($1)")
            .bind(lock_key)
            .fetch_one(&mut *connection)
            .await?;
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_locked(
        &self,
        connection: &mut PoolConnection<Postgres>,
        run_id: RunId,
        node_id: &str,
        config: &DiscordMessageConfig,
        destination: MessageDestination,
        credential: autofactum_discord_adapter::DiscordCredential,
        idempotency_key: &str,
        request_sha256: &[u8; 32],
        output_schema_sha256: &[u8; 32],
    ) -> Result<ExecuteOutcome, DiscordWorkerError> {
        let factory_id = self.repository.factory_id().await?.into_uuid();
        let destination_json = serde_json::to_value(&destination)?;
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
        .bind(&config.connection)
        .bind(idempotency_key)
        .bind(&destination_json)
        .bind(request_sha256.as_slice())
        .bind(factory_id)
        .fetch_optional(&mut **connection)
        .await?
        .is_some();

        let row = sqlx::query(
            "SELECT id, run_id, node_id, connection_id, destination,
                    request_sha256, provider_message_id, status
             FROM provider_deliveries
             WHERE factory_id = $1 AND provider = 'discord' AND idempotency_key = $2",
        )
        .bind(factory_id)
        .bind(idempotency_key)
        .fetch_one(&mut **connection)
        .await?;
        let delivery_id: Uuid = row.try_get("id")?;
        let stored_digest: Vec<u8> = row.try_get("request_sha256")?;
        let metadata_matches = row.try_get::<Uuid, _>("run_id")? == run_id.into_uuid()
            && row.try_get::<String, _>("node_id")? == node_id
            && row.try_get::<String, _>("connection_id")? == config.connection
            && row.try_get::<Value, _>("destination")? == destination_json
            && stored_digest.as_slice() == request_sha256;
        if !metadata_matches {
            self.fail_delivery(
                run_id,
                node_id,
                Some(delivery_id),
                "request_digest_conflict",
                false,
            )
            .await?;
            return Err(DiscordWorkerError::DigestConflict);
        }

        let status: String = row.try_get("status")?;
        if status == "succeeded" {
            let provider_message_id: String = row
                .try_get::<Option<String>, _>("provider_message_id")?
                .ok_or(DiscordWorkerError::InvalidStoredDelivery)?;
            let receipt = receipt_value(&provider_message_id);
            self.finalize_delivery(
                run_id,
                node_id,
                delivery_id,
                request_sha256,
                &provider_message_id,
                &receipt,
                output_schema_sha256,
            )
            .await?;
            return Ok(ExecuteOutcome::Completed);
        }
        if status == "failed" {
            self.fail_delivery(
                run_id,
                node_id,
                Some(delivery_id),
                "previous_delivery_failed",
                false,
            )
            .await?;
            return Err(DiscordWorkerError::PreviousFailure);
        }
        if !inserted {
            self.fail_delivery(
                run_id,
                node_id,
                Some(delivery_id),
                "delivery_outcome_uncertain",
                false,
            )
            .await?;
            return Err(DiscordWorkerError::UnresolvedDelivery);
        }

        let request = SendMessageRequest {
            destination,
            content: config.content.clone(),
            reply_to_message_id: config.reply_to_message_id.clone(),
            idempotency_key: idempotency_key.to_owned(),
        };
        let receipt = match self.delivery.send_message(&credential, &request).await {
            Ok(receipt) => receipt,
            Err(error) => {
                let definite = is_definite_rejection(&error);
                let reason = if definite {
                    "provider_rejected"
                } else {
                    "delivery_outcome_uncertain"
                };
                self.fail_delivery(run_id, node_id, Some(delivery_id), reason, definite)
                    .await?;
                return Err(if definite {
                    DiscordWorkerError::ProviderRejected
                } else {
                    DiscordWorkerError::UnresolvedDelivery
                });
            }
        };
        let output = serde_json::to_value(&receipt)?;
        self.finalize_delivery(
            run_id,
            node_id,
            delivery_id,
            request_sha256,
            &receipt.provider_message_id,
            &output,
            output_schema_sha256,
        )
        .await?;
        Ok(ExecuteOutcome::Completed)
    }

    #[allow(clippy::too_many_arguments)]
    async fn finalize_delivery(
        &self,
        run_id: RunId,
        node_id: &str,
        delivery_id: Uuid,
        request_sha256: &[u8; 32],
        provider_message_id: &str,
        output: &Value,
        output_schema_sha256: &[u8; 32],
    ) -> Result<(), DiscordWorkerError> {
        let factory_id = self.repository.factory_id().await?.into_uuid();
        let mut transaction = self.pool.begin().await?;
        let delivery = sqlx::query(
            "UPDATE provider_deliveries
             SET status = 'succeeded', provider_message_id = $4, updated_at = now()
             WHERE factory_id = $1 AND id = $2 AND request_sha256 = $3 AND status = 'reserved'
             RETURNING id",
        )
        .bind(factory_id)
        .bind(delivery_id)
        .bind(request_sha256.as_slice())
        .bind(provider_message_id)
        .fetch_optional(&mut *transaction)
        .await?;
        if delivery.is_none() {
            let row = sqlx::query(
                "SELECT status, request_sha256, provider_message_id
                 FROM provider_deliveries WHERE factory_id = $1 AND id = $2",
            )
            .bind(factory_id)
            .bind(delivery_id)
            .fetch_one(&mut *transaction)
            .await?;
            let stored_digest: Vec<u8> = row.try_get("request_sha256")?;
            if row.try_get::<String, _>("status")? != "succeeded"
                || stored_digest.as_slice() != request_sha256
                || row
                    .try_get::<Option<String>, _>("provider_message_id")?
                    .as_deref()
                    != Some(provider_message_id)
            {
                return Err(DiscordWorkerError::DigestConflict);
            }
        }

        let completed = sqlx::query(
            "UPDATE node_executions
             SET status = 'succeeded', output = $4, output_schema_sha256 = $5,
                 updated_at = now()
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3 AND status = 'running'
             RETURNING attempt",
        )
        .bind(factory_id)
        .bind(run_id.into_uuid())
        .bind(node_id)
        .bind(output)
        .bind(output_schema_sha256.as_slice())
        .fetch_optional(&mut *transaction)
        .await?;
        if completed.is_some() {
            insert_event(
                &mut transaction,
                factory_id,
                run_id,
                "node.succeeded",
                &json!({
                    "node_id": node_id,
                    "output": output,
                    "output_schema_sha256": hex_digest(output_schema_sha256),
                    "runtime_sha256": null,
                }),
            )
            .await?;
        } else {
            let status: String = sqlx::query_scalar(
                "SELECT status FROM node_executions WHERE factory_id = $1 AND run_id = $2 AND node_id = $3",
            )
            .bind(factory_id)
            .bind(run_id.into_uuid())
            .bind(node_id)
            .fetch_one(&mut *transaction)
            .await?;
            if status != "succeeded" {
                return Err(DiscordWorkerError::NodeStateConflict);
            }
        }

        let remaining: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM node_executions
                WHERE factory_id = $1 AND run_id = $2 AND status <> 'succeeded'
             )",
        )
        .bind(factory_id)
        .bind(run_id.into_uuid())
        .fetch_one(&mut *transaction)
        .await?;
        if !remaining {
            let transitioned = sqlx::query(
                "UPDATE workflow_runs
                 SET status = 'succeeded', revision = revision + 1, updated_at = now()
                 WHERE factory_id = $1 AND id = $2 AND status = 'running'
                 RETURNING id",
            )
            .bind(factory_id)
            .bind(run_id.into_uuid())
            .fetch_optional(&mut *transaction)
            .await?;
            if transitioned.is_some() {
                insert_event(
                    &mut transaction,
                    factory_id,
                    run_id,
                    "run.succeeded",
                    &json!({}),
                )
                .await?;
            }
        }
        transaction.commit().await?;
        Ok(())
    }

    async fn fail_delivery(
        &self,
        run_id: RunId,
        node_id: &str,
        delivery_id: Option<Uuid>,
        reason: &'static str,
        mark_delivery_failed: bool,
    ) -> Result<(), DiscordWorkerError> {
        let factory_id = self.repository.factory_id().await?.into_uuid();
        let mut transaction = self.pool.begin().await?;
        if mark_delivery_failed && let Some(delivery_id) = delivery_id {
            sqlx::query(
                "UPDATE provider_deliveries
                 SET status = 'failed', updated_at = now()
                 WHERE factory_id = $1 AND id = $2 AND status = 'reserved'",
            )
            .bind(factory_id)
            .bind(delivery_id)
            .execute(&mut *transaction)
            .await?;
        }
        let node_changed = sqlx::query(
            "UPDATE node_executions SET status = 'failed', updated_at = now()
             WHERE factory_id = $1 AND run_id = $2 AND node_id = $3 AND status IN ('pending', 'running')",
        )
        .bind(factory_id)
        .bind(run_id.into_uuid())
        .bind(node_id)
        .execute(&mut *transaction)
        .await?
        .rows_affected()
            == 1;
        if node_changed {
            sqlx::query(
                "UPDATE workflow_runs
                 SET status = 'failed', revision = revision + 1, updated_at = now()
                 WHERE factory_id = $1 AND id = $2 AND status IN ('pending', 'running')",
            )
            .bind(factory_id)
            .bind(run_id.into_uuid())
            .execute(&mut *transaction)
            .await?;
            insert_event(
                &mut transaction,
                factory_id,
                run_id,
                "discord.delivery_failed",
                &json!({"node_id": node_id, "reason": reason}),
            )
            .await?;
            insert_event(
                &mut transaction,
                factory_id,
                run_id,
                "node.failed",
                &json!({"node_id": node_id, "error": reason}),
            )
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExecuteOutcome {
    Completed,
    Busy,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CanonicalRequest<'a> {
    contract_version: &'a str,
    connection: &'a str,
    guild_id: &'a str,
    channel_id: &'a str,
    thread_id: Option<&'a str>,
    reply_to_message_id: Option<&'a str>,
    content: &'a str,
}

fn canonical_request_digest(config: &DiscordMessageConfig) -> Result<[u8; 32], serde_json::Error> {
    let request = CanonicalRequest {
        contract_version: &config.contract_version,
        connection: &config.connection,
        guild_id: &config.guild_id,
        channel_id: &config.channel_id,
        thread_id: config.thread_id.as_deref(),
        reply_to_message_id: config.reply_to_message_id.as_deref(),
        content: &config.content,
    };
    Ok(Sha256::digest(serde_json::to_vec(&request)?).into())
}

fn advisory_lock_key(idempotency_key: &str) -> i64 {
    let digest = Sha256::digest(idempotency_key.as_bytes());
    i64::from_be_bytes(
        digest[..8]
            .try_into()
            .expect("digest prefix has eight bytes"),
    )
}

fn receipt_value(provider_message_id: &str) -> Value {
    serde_json::to_value(MessageReceipt {
        provider: PROVIDER,
        provider_message_id: provider_message_id.to_owned(),
    })
    .expect("message receipt is serializable")
}

fn is_definite_rejection(error: &DiscordError) -> bool {
    matches!(
        error,
        DiscordError::CredentialRejected
            | DiscordError::RequestRejected(_)
            | DiscordError::InvalidMessage
            | DiscordError::InvalidDestination
    )
}

async fn insert_event(
    transaction: &mut sqlx::Transaction<'_, Postgres>,
    factory_id: Uuid,
    run_id: RunId,
    kind: &str,
    payload: &Value,
) -> Result<(), sqlx::Error> {
    let sequence: i64 = sqlx::query_scalar(
        "UPDATE workflow_runs
         SET next_event_sequence = next_event_sequence + 1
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

fn hex_digest(digest: &[u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Debug, Error)]
pub enum DiscordWorkerError {
    #[error("storage operation failed")]
    Storage(#[from] StoreError),
    #[error("database operation failed")]
    Database(#[from] sqlx::Error),
    #[error("workflow operation failed")]
    Workflow(#[from] autofactum_workflow_schema::WorkflowContractError),
    #[error("workflow serialization failed")]
    Json(#[from] serde_json::Error),
    #[error("Discord node configuration is invalid")]
    InvalidConfiguration,
    #[error("Discord output contract is invalid")]
    OutputContract,
    #[error("Discord connection is unavailable")]
    ConnectionUnavailable,
    #[error("Discord destination is not allowed")]
    DestinationNotAllowed,
    #[error("Discord delivery request conflicts with its durable reservation")]
    DigestConflict,
    #[error("Discord delivery has an unresolved outcome")]
    UnresolvedDelivery,
    #[error("Discord provider rejected the delivery")]
    ProviderRejected,
    #[error("Discord delivery previously failed")]
    PreviousFailure,
    #[error("stored Discord delivery is invalid")]
    InvalidStoredDelivery,
    #[error("Discord node state conflicted during completion")]
    NodeStateConflict,
}

impl DiscordWorkerError {
    pub const fn safe_message(&self) -> &'static str {
        match self {
            Self::InvalidConfiguration => "Discord delivery configuration is invalid",
            Self::OutputContract => "Discord delivery output contract is invalid",
            Self::ConnectionUnavailable => "Discord connection is unavailable",
            Self::DestinationNotAllowed => "Discord destination is not allowed",
            Self::DigestConflict => "Discord delivery request conflicted",
            Self::UnresolvedDelivery => "Discord delivery outcome is unresolved",
            Self::ProviderRejected | Self::PreviousFailure => "Discord delivery was rejected",
            Self::InvalidStoredDelivery | Self::NodeStateConflict => {
                "Discord durable delivery state is invalid"
            }
            Self::Storage(_) | Self::Database(_) => "storage operation failed",
            Self::Workflow(_) | Self::Json(_) => "workflow contract validation failed",
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        path::Path,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
        time::Duration,
    };

    use autofactum_discord_adapter::{
        ConfigureDiscordConnection, DiscordCredential, VerifiedDiscordApplication,
    };
    use autofactum_domain::{BlueprintVersionId, RunStatus};
    use autofactum_storage::{NewBlueprintVersion, NewRun};
    use autofactum_workflow_schema::WorkflowSource;
    use sqlx::PgPool;

    use super::*;

    #[derive(Clone)]
    struct MockDiscord {
        calls: Arc<AtomicUsize>,
        delay: Duration,
    }

    impl DiscordControlPort for MockDiscord {
        async fn verify_credential(
            &self,
            _: &DiscordCredential,
        ) -> Result<VerifiedDiscordApplication, DiscordError> {
            Ok(VerifiedDiscordApplication {
                application_id: "999".into(),
                public_key: [7; 32],
            })
        }

        async fn verify_destination(
            &self,
            _: &DiscordCredential,
            _: &MessageDestination,
        ) -> Result<(), DiscordError> {
            Ok(())
        }
    }

    impl MessageDeliveryPort for MockDiscord {
        async fn send_message(
            &self,
            _: &DiscordCredential,
            _: &SendMessageRequest,
        ) -> Result<MessageReceipt, DiscordError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.delay).await;
            Ok(MessageReceipt {
                provider: "discord",
                provider_message_id: "777".into(),
            })
        }
    }

    fn config(channel: &str) -> DiscordMessageConfig {
        DiscordMessageConfig {
            contract_version: "autofactum.dev/v1alpha1".into(),
            connection: "production".into(),
            guild_id: "111".into(),
            channel_id: channel.into(),
            thread_id: None,
            reply_to_message_id: None,
            content: "deployment complete".into(),
        }
    }

    fn bundle(channel: &str) -> WorkflowBundle {
        WorkflowBundle::parse(
            &format!(
                r#"
apiVersion: autofactum.dev/v1alpha1
kind: Workflow
metadata: {{name: discord-test}}
spec:
  nodes:
    - id: notify
      machine: discord.message
      with:
        contractVersion: autofactum.dev/v1alpha1
        connection: production
        guildId: '111'
        channelId: '{channel}'
        content: deployment complete
      output:
        schema:
          inline:
            type: object
            additionalProperties: false
            required: [provider, providerMessageId]
            properties:
              provider: {{const: discord}}
              providerMessageId: {{type: string}}
"#
            ),
            Default::default(),
            WorkflowSource {
                repository: "example/workflows".into(),
                commit: "a".repeat(40),
                path: "discord.yaml".into(),
            },
        )
        .unwrap()
    }

    async fn create_run(pool: &PgPool, channel: &str) -> (PgRunRepository, RunId) {
        let repository = PgRunRepository::new(pool.clone());
        let blueprint_id = BlueprintVersionId::new();
        let run_id = RunId::new();
        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: blueprint_id,
                name: format!("discord-test-{run_id:?}"),
                version: "test".into(),
                definition: serde_json::to_value(bundle(channel)).unwrap(),
                content_sha256: Sha256::digest(run_id.into_uuid().as_bytes()).into(),
            })
            .await
            .unwrap();
        repository
            .create_run(&NewRun {
                id: run_id,
                blueprint_version_id: blueprint_id,
                input: json!({}),
                input_sha256: [2; 32],
            })
            .await
            .unwrap();
        repository
            .initialize_nodes(run_id, &["notify".into()])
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
        (repository, run_id)
    }

    async fn worker(
        pool: &PgPool,
        directory: &Path,
        mock: MockDiscord,
        allowed_channel: &str,
    ) -> DiscordWorker<MockDiscord> {
        let connections =
            DiscordConnectionService::new(pool.clone(), mock.clone(), directory.to_owned());
        connections
            .configure(
                "production",
                ConfigureDiscordConnection {
                    bot_token: "test-token".into(),
                    destinations: vec![MessageDestination {
                        guild_id: "111".into(),
                        channel_id: allowed_channel.into(),
                        thread_id: None,
                    }],
                },
            )
            .await
            .unwrap();
        DiscordWorker::new(
            PgRunRepository::new(pool.clone()),
            pool.clone(),
            mock,
            directory.to_owned(),
        )
    }

    async fn seed_delivery(
        pool: &PgPool,
        run_id: RunId,
        status: &str,
        digest: &[u8; 32],
        provider_message_id: Option<&str>,
    ) {
        sqlx::query(
            "INSERT INTO discord_connection_lifecycle(connection_id,status)
             VALUES('production','ready')
             ON CONFLICT (factory_id,connection_id) DO NOTHING",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO provider_deliveries
                (id, run_id, node_id, provider, connection_id, idempotency_key,
                 destination, request_sha256, provider_message_id, status)
             VALUES ($1, $2, 'notify', 'discord', 'production', $3, $4, $5, $6, $7)",
        )
        .bind(Uuid::now_v7())
        .bind(run_id.into_uuid())
        .bind(format!("discord:{}:notify:1", run_id.into_uuid()))
        .bind(json!({"guildId":"111","channelId":"222"}))
        .bind(digest.as_slice())
        .bind(provider_message_id)
        .bind(status)
        .execute(pool)
        .await
        .unwrap();
    }

    #[test]
    fn canonical_digest_is_stable_and_sensitive_to_request_changes() {
        let first = canonical_request_digest(&config("222")).unwrap();
        assert_eq!(first, canonical_request_digest(&config("222")).unwrap());
        assert_ne!(first, canonical_request_digest(&config("223")).unwrap());
        let mut changed = config("222");
        changed.content = "different".into();
        assert_ne!(first, canonical_request_digest(&changed).unwrap());
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn successful_delivery_is_atomic_and_duplicate_tick_does_not_send(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let mock = MockDiscord {
            calls: calls.clone(),
            delay: Duration::ZERO,
        };
        let (repository, run_id) = create_run(&pool, "222").await;
        let worker = worker(&pool, directory.path(), mock, "222").await;

        assert_eq!(worker.tick().await.unwrap(), DiscordTickOutcome::Advanced);
        assert_eq!(
            worker.tick().await.unwrap(),
            DiscordTickOutcome::NotCandidate
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            repository.load_run(run_id).await.unwrap().status,
            RunStatus::Succeeded
        );
        let node = repository
            .load_node_executions(run_id)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(node.status, NodeExecutionStatus::Succeeded);
        assert_eq!(node.output.unwrap()["providerMessageId"], "777");
        let events = repository.load_events(run_id).await.unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "node.succeeded")
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "run.succeeded")
                .count(),
            1
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn concurrent_workers_send_at_most_once(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let mock = MockDiscord {
            calls: calls.clone(),
            delay: Duration::from_millis(100),
        };
        create_run(&pool, "222").await;
        let first = worker(&pool, directory.path(), mock.clone(), "222").await;
        let second = DiscordWorker::new(
            PgRunRepository::new(pool.clone()),
            pool.clone(),
            mock,
            directory.path().to_owned(),
        );
        let (left, right) = tokio::join!(first.tick(), second.tick());
        let outcomes = [left.unwrap(), right.unwrap()];
        assert!(outcomes.contains(&DiscordTickOutcome::Advanced));
        assert!(outcomes.contains(&DiscordTickOutcome::Busy));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn invalid_destination_fails_before_provider_call(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let mock = MockDiscord {
            calls: calls.clone(),
            delay: Duration::ZERO,
        };
        let (repository, run_id) = create_run(&pool, "999").await;
        let worker = worker(&pool, directory.path(), mock, "222").await;
        assert!(matches!(
            worker.tick().await,
            Err(DiscordWorkerError::DestinationNotAllowed)
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            repository.load_run(run_id).await.unwrap().status,
            RunStatus::Failed
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn durable_success_is_reconciled_without_resending(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let mock = MockDiscord {
            calls: calls.clone(),
            delay: Duration::ZERO,
        };
        let (repository, run_id) = create_run(&pool, "222").await;
        repository.claim_node(run_id, "notify").await.unwrap();
        let digest = canonical_request_digest(&config("222")).unwrap();
        seed_delivery(&pool, run_id, "succeeded", &digest, Some("777")).await;
        let worker = worker(&pool, directory.path(), mock, "222").await;
        assert_eq!(worker.tick().await.unwrap(), DiscordTickOutcome::Advanced);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            repository.load_run(run_id).await.unwrap().status,
            RunStatus::Succeeded
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn digest_conflict_and_unresolved_reservation_fail_closed(pool: PgPool) {
        for conflict in [true, false] {
            let directory = tempfile::tempdir().unwrap();
            let calls = Arc::new(AtomicUsize::new(0));
            let mock = MockDiscord {
                calls: calls.clone(),
                delay: Duration::ZERO,
            };
            let (repository, run_id) = create_run(&pool, "222").await;
            repository.claim_node(run_id, "notify").await.unwrap();
            let digest = if conflict {
                [9; 32]
            } else {
                canonical_request_digest(&config("222")).unwrap()
            };
            seed_delivery(&pool, run_id, "reserved", &digest, None).await;
            let worker = worker(&pool, directory.path(), mock, "222").await;
            let result = worker.tick().await;
            if conflict {
                assert!(matches!(result, Err(DiscordWorkerError::DigestConflict)));
            } else {
                assert!(matches!(
                    result,
                    Err(DiscordWorkerError::UnresolvedDelivery)
                ));
            }
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            let serialized = repository
                .load_events(run_id)
                .await
                .unwrap()
                .into_iter()
                .map(|event| format!("{} {}", event.kind, event.payload))
                .collect::<String>();
            assert!(!serialized.contains("deployment complete"));
            assert!(!serialized.contains("test-token"));
        }
    }
}
