use std::collections::HashMap;

use autofactum_domain::{RunId, RunStatus};
use autofactum_storage::{NodeExecutionRecord, NodeExecutionStatus, PgRunRepository, StoreError};
use autofactum_workflow_schema::{Blueprint, Node, ValidationError};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum MachineError {
    #[error("unsupported fixture machine: {0}")]
    Unsupported(String),
}

pub trait Machine: Send + Sync {
    fn execute(&self, node: &Node, input: &Value) -> Result<Value, MachineError>;
}

#[derive(Debug, Default)]
pub struct FixtureMachine;

impl Machine for FixtureMachine {
    fn execute(&self, node: &Node, input: &Value) -> Result<Value, MachineError> {
        match node.machine.as_str() {
            "fixture.manual-proposal" => Ok(serde_json::json!({
                "proposal": node.with,
                "input": input,
            })),
            "fixture.investigate" => Ok(serde_json::json!({
                "repository": node.with.get("repository"),
                "finding": format!(
                    "deterministic findings for {}",
                    node.with
                        .get("repository")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown")
                ),
                "proposal": input,
            })),
            "fixture.join" => Ok(serde_json::json!({"findings": input})),
            "fixture.generate-specification" => Ok(serde_json::json!({
                "title": "Fixture implementation specification",
                "findings": input,
            })),
            "fixture.propose-pull-request" => Ok(serde_json::json!({
                "url": "https://example.invalid/autofactum/pull/fixture",
                "specification": input,
            })),
            "fixture.inspect" => Ok(serde_json::json!({
                "inspection": "complete",
                "pull_request": input,
            })),
            other => Err(MachineError::Unsupported(other.to_owned())),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SchedulerOutcome {
    AwaitingApproval { node_id: String },
    Complete,
}

#[derive(Debug, Error)]
pub enum SchedulerError {
    #[error(transparent)]
    Blueprint(#[from] ValidationError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Machine(#[from] MachineError),
    #[error("workflow cannot make progress")]
    Deadlocked,
    #[error("run is in unsupported state: {0:?}")]
    UnsupportedRunState(RunStatus),
    #[error("dependency output is missing for node {0}")]
    MissingOutput(String),
}

#[derive(Debug, Clone)]
pub struct FixtureScheduler {
    repository: PgRunRepository,
}

impl FixtureScheduler {
    #[must_use]
    pub fn new(repository: PgRunRepository) -> Self {
        Self { repository }
    }

    pub async fn advance(
        &self,
        run_id: RunId,
        blueprint: &Blueprint,
        approve_pending: bool,
    ) -> Result<SchedulerOutcome, SchedulerError> {
        blueprint.validate()?;
        let node_ids: Vec<String> = blueprint.nodes.iter().map(|node| node.id.clone()).collect();
        self.repository.initialize_nodes(run_id, &node_ids).await?;

        let mut run = self.repository.load_run(run_id).await?;
        if run.status == RunStatus::Pending {
            run = self
                .repository
                .transition_run(
                    run_id,
                    run.revision,
                    RunStatus::Pending,
                    RunStatus::Running,
                    "run.started",
                    &serde_json::json!({"mode": "fixture"}),
                )
                .await?;
        }

        if run.status == RunStatus::Succeeded {
            return Ok(SchedulerOutcome::Complete);
        }

        if run.status == RunStatus::AwaitingApproval {
            let awaiting = self
                .repository
                .load_node_executions(run_id)
                .await?
                .into_iter()
                .find(|node| node.status == NodeExecutionStatus::AwaitingApproval)
                .ok_or(SchedulerError::Deadlocked)?;

            if !approve_pending {
                return Ok(SchedulerOutcome::AwaitingApproval {
                    node_id: awaiting.node_id,
                });
            }

            let approval_node = blueprint
                .nodes
                .iter()
                .find(|node| node.id == awaiting.node_id)
                .ok_or(SchedulerError::Deadlocked)?;
            run = self
                .repository
                .approve_node(
                    run_id,
                    &awaiting.node_id,
                    &action_digest(approval_node),
                    "fixture-operator",
                )
                .await?;
        }

        if run.status != RunStatus::Running {
            return Err(SchedulerError::UnsupportedRunState(run.status));
        }

        loop {
            let executions = self.repository.load_node_executions(run_id).await?;
            let by_id: HashMap<&str, &NodeExecutionRecord> = executions
                .iter()
                .map(|execution| (execution.node_id.as_str(), execution))
                .collect();

            if executions
                .iter()
                .all(|execution| execution.status == NodeExecutionStatus::Succeeded)
            {
                let current = self.repository.load_run(run_id).await?;
                self.repository
                    .transition_run(
                        run_id,
                        current.revision,
                        RunStatus::Running,
                        RunStatus::Succeeded,
                        "run.succeeded",
                        &serde_json::json!({"mode": "fixture"}),
                    )
                    .await?;
                return Ok(SchedulerOutcome::Complete);
            }

            let node = blueprint
                .nodes
                .iter()
                .find(|node| {
                    by_id
                        .get(node.id.as_str())
                        .is_some_and(|execution| execution.status == NodeExecutionStatus::Running)
                })
                .or_else(|| {
                    blueprint.nodes.iter().find(|node| {
                        by_id.get(node.id.as_str()).is_some_and(|execution| {
                            execution.status == NodeExecutionStatus::Pending
                        }) && node.needs.iter().all(|dependency| {
                            by_id.get(dependency.as_str()).is_some_and(|execution| {
                                execution.status == NodeExecutionStatus::Succeeded
                            })
                        })
                    })
                })
                .ok_or(SchedulerError::Deadlocked)?;

            let execution = by_id
                .get(node.id.as_str())
                .copied()
                .ok_or(SchedulerError::Deadlocked)?;

            if execution.status == NodeExecutionStatus::Pending {
                if let Some(approval) = &node.approval {
                    self.repository
                        .request_node_approval(
                            run_id,
                            &node.id,
                            &approval.policy,
                            &action_digest(node),
                        )
                        .await?;
                    return Ok(SchedulerOutcome::AwaitingApproval {
                        node_id: node.id.clone(),
                    });
                }
                self.repository.claim_node(run_id, &node.id).await?;
            }

            let input = node_input(node, &by_id, &run.input)?;
            let output = FixtureMachine.execute(node, &input)?;
            self.repository
                .complete_node(run_id, &node.id, &output)
                .await?;
        }
    }
}

#[derive(Clone)]
pub struct OpenClawNodeExecutor {
    repository: PgRunRepository,
    service: autofactum_model_provider::openclaw_a2a::OpenClawA2aService,
}

impl OpenClawNodeExecutor {
    #[must_use]
    pub fn new(
        repository: PgRunRepository,
        service: autofactum_model_provider::openclaw_a2a::OpenClawA2aService,
    ) -> Self {
        Self {
            repository,
            service,
        }
    }

    pub async fn execute(
        &self,
        run_id: RunId,
        node_id: &str,
        prompt: &str,
    ) -> Result<Value, OpenClawExecutionError> {
        let execution = self
            .repository
            .load_node_executions(run_id)
            .await?
            .into_iter()
            .find(|execution| execution.node_id == node_id)
            .ok_or_else(|| OpenClawExecutionError::NodeNotFound(node_id.to_owned()))?;
        if execution.status == NodeExecutionStatus::Succeeded {
            return execution
                .output
                .ok_or_else(|| OpenClawExecutionError::MissingOutput(node_id.to_owned()));
        }
        if execution.status == NodeExecutionStatus::Pending {
            self.repository.claim_node(run_id, node_id).await?;
        } else if execution.status != NodeExecutionStatus::Running {
            return Err(OpenClawExecutionError::InvalidNodeState {
                node_id: node_id.to_owned(),
                status: execution.status,
            });
        }

        let run_uuid = run_id.into_uuid();
        let message_id = format!("run-{run_uuid}-node-{node_id}");
        let context_id = format!("run-{run_uuid}");
        let reply = self
            .service
            .invoke(&message_id, Some(&context_id), prompt)
            .await?;
        let output = serde_json::json!({
            "provider": "openclaw-a2a",
            "task_id": reply.task_id,
            "context_id": reply.context_id,
            "artifact": reply.output,
        });
        let completed = self
            .repository
            .complete_node(run_id, node_id, &output)
            .await?;
        completed
            .output
            .ok_or_else(|| OpenClawExecutionError::MissingOutput(node_id.to_owned()))
    }
}

#[derive(Debug, Error)]
pub enum OpenClawExecutionError {
    #[error("node execution not found: {0}")]
    NodeNotFound(String),
    #[error("node output is missing: {0}")]
    MissingOutput(String),
    #[error("node {node_id} is in invalid state {status:?}")]
    InvalidNodeState {
        node_id: String,
        status: NodeExecutionStatus,
    },
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    OpenClaw(#[from] autofactum_model_provider::openclaw_a2a::OpenClawA2aError),
}

fn node_input(
    node: &Node,
    executions: &HashMap<&str, &NodeExecutionRecord>,
    run_input: &Value,
) -> Result<Value, SchedulerError> {
    if node.needs.is_empty() {
        return Ok(run_input.clone());
    }

    let mut input = Map::new();
    for dependency in &node.needs {
        let output = executions
            .get(dependency.as_str())
            .and_then(|execution| execution.output.clone())
            .ok_or_else(|| SchedulerError::MissingOutput(dependency.clone()))?;
        input.insert(dependency.clone(), output);
    }
    Ok(Value::Object(input))
}

fn action_digest(node: &Node) -> [u8; 32] {
    let bytes = serde_json::to_vec(node).expect("node serialization is infallible");
    Sha256::digest(bytes).into()
}

#[cfg(test)]
mod tests {
    use autofactum_domain::{BlueprintVersionId, RunId, RunStatus};
    use autofactum_storage::{NewBlueprintVersion, NewRun, NodeExecutionStatus, PgRunRepository};
    use autofactum_workflow_schema::Blueprint;
    use serde_json::json;
    use sqlx::PgPool;

    use super::{FixtureScheduler, SchedulerOutcome};

    fn example_blueprint() -> Blueprint {
        serde_json::from_str(include_str!("../../../examples/investigation-to-spec.json"))
            .expect("example blueprint parses")
    }

    async fn create_run(pool: &PgPool, blueprint: &Blueprint) -> (PgRunRepository, RunId) {
        let repository = PgRunRepository::new(pool.clone());
        let blueprint_id = BlueprintVersionId::new();
        let run_id = RunId::new();

        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: blueprint_id,
                name: blueprint.name.clone(),
                version: "fixture-test".into(),
                definition: serde_json::to_value(blueprint).unwrap(),
                content_sha256: [7; 32],
            })
            .await
            .unwrap();
        repository
            .create_run(&NewRun {
                id: run_id,
                blueprint_version_id: blueprint_id,
                input: json!({"proposal": "bootstrap scheduling"}),
                input_sha256: [8; 32],
            })
            .await
            .unwrap();

        (repository, run_id)
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn fixture_blueprint_pauses_and_resumes_after_restart(pool: PgPool) {
        let blueprint = example_blueprint();
        let (repository, run_id) = create_run(&pool, &blueprint).await;
        let scheduler = FixtureScheduler::new(repository.clone());

        let outcome = scheduler.advance(run_id, &blueprint, false).await.unwrap();
        assert_eq!(
            outcome,
            SchedulerOutcome::AwaitingApproval {
                node_id: "propose-pull-request".into()
            }
        );

        let nodes = repository.load_node_executions(run_id).await.unwrap();
        assert_eq!(
            nodes
                .iter()
                .find(|node| node.node_id == "investigate-repository-a")
                .unwrap()
                .status,
            NodeExecutionStatus::Succeeded
        );
        assert_eq!(
            nodes
                .iter()
                .find(|node| node.node_id == "investigate-repository-b")
                .unwrap()
                .status,
            NodeExecutionStatus::Succeeded
        );
        assert_eq!(
            nodes
                .iter()
                .find(|node| node.node_id == "inspect-lineage")
                .unwrap()
                .status,
            NodeExecutionStatus::Pending
        );

        drop(scheduler);
        let restarted = FixtureScheduler::new(PgRunRepository::new(pool));
        assert_eq!(
            restarted.advance(run_id, &blueprint, true).await.unwrap(),
            SchedulerOutcome::Complete
        );

        let events_before_retry = repository.load_events(run_id).await.unwrap();
        assert_eq!(
            restarted.advance(run_id, &blueprint, true).await.unwrap(),
            SchedulerOutcome::Complete
        );
        let events_after_retry = repository.load_events(run_id).await.unwrap();
        assert_eq!(events_after_retry, events_before_retry);
        assert_eq!(
            repository.load_run(run_id).await.unwrap().status,
            RunStatus::Succeeded
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn running_node_resumes_without_duplicate_start_event(pool: PgPool) {
        let blueprint = example_blueprint();
        let (repository, run_id) = create_run(&pool, &blueprint).await;
        let node_ids: Vec<String> = blueprint.nodes.iter().map(|node| node.id.clone()).collect();
        repository
            .initialize_nodes(run_id, &node_ids)
            .await
            .unwrap();

        let run = repository.load_run(run_id).await.unwrap();
        repository
            .transition_run(
                run_id,
                run.revision,
                RunStatus::Pending,
                RunStatus::Running,
                "run.started",
                &json!({"mode": "fixture"}),
            )
            .await
            .unwrap();
        repository.claim_node(run_id, "proposal").await.unwrap();

        let restarted = FixtureScheduler::new(PgRunRepository::new(pool));
        assert_eq!(
            restarted.advance(run_id, &blueprint, false).await.unwrap(),
            SchedulerOutcome::AwaitingApproval {
                node_id: "propose-pull-request".into()
            }
        );

        let events = repository.load_events(run_id).await.unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| {
                    event.kind == "node.started"
                        && event.payload.get("node_id") == Some(&json!("proposal"))
                })
                .count(),
            1
        );
    }
}

#[cfg(test)]
mod openclaw_tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use autofactum_domain::{BlueprintVersionId, RunId};
    use autofactum_model_provider::openclaw_a2a::OpenClawA2aService;
    use autofactum_storage::{NewBlueprintVersion, NewRun, PgRunRepository};
    use axum::{Json, Router, extract::State, routing::post};
    use serde_json::{Value, json};
    use sqlx::PgPool;

    use super::OpenClawNodeExecutor;

    #[derive(Clone)]
    struct MockA2a {
        calls: Arc<AtomicUsize>,
    }

    async fn send_message(State(state): State<MockA2a>, Json(body): Json<Value>) -> Json<Value> {
        state.calls.fetch_add(1, Ordering::SeqCst);
        let message = &body["params"]["message"];
        let message_id = message["messageId"].as_str().unwrap();
        let text = message["parts"][0]["text"].as_str().unwrap();
        let output = if text == "Reply with exactly OPENCLAW_READY. Do not use tools." {
            "OPENCLAW_READY".to_owned()
        } else {
            format!("artifact:{text}")
        };
        Json(json!({
            "jsonrpc": "2.0",
            "id": message_id,
            "result": {"task": {
                "id": format!("task-{message_id}"),
                "contextId": message["contextId"].as_str().unwrap_or("probe-context"),
                "status": {"state": "TASK_STATE_COMPLETED"},
                "artifacts": [{"parts": [{"text": output}]}]
            }}
        }))
    }

    async fn mock_a2a() -> (String, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route("/a2a/v1", post(send_message))
            .with_state(MockA2a {
                calls: calls.clone(),
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}/a2a/v1"), calls)
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn completed_openclaw_node_is_not_called_or_recorded_twice(pool: PgPool) {
        let (endpoint, calls) = mock_a2a().await;
        let repository = PgRunRepository::new(pool);
        let blueprint_id = BlueprintVersionId::new();
        let run_id = RunId::new();
        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: blueprint_id,
                name: "openclaw-test".into(),
                version: "test".into(),
                definition: json!({}),
                content_sha256: [1; 32],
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
            .initialize_nodes(run_id, &["investigate".into()])
            .await
            .unwrap();

        let directory = tempfile::tempdir().unwrap();
        let service =
            OpenClawA2aService::new(repository.clone(), directory.path().join("openclaw-token"));
        service
            .configure(
                endpoint,
                "autofactum-runtime".into(),
                "runtime-token".into(),
            )
            .await
            .unwrap();
        let executor = OpenClawNodeExecutor::new(repository.clone(), service);
        let first = executor
            .execute(run_id, "investigate", "inspect issue 24")
            .await
            .unwrap();
        let retry = executor
            .execute(run_id, "investigate", "inspect issue 24")
            .await
            .unwrap();
        assert_eq!(first, retry);
        assert_eq!(first["artifact"], "artifact:inspect issue 24");
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let events = repository.load_events(run_id).await.unwrap();
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "node.started")
                .count(),
            1
        );
        assert_eq!(
            events
                .iter()
                .filter(|event| event.kind == "node.succeeded")
                .count(),
            1
        );
    }
}
