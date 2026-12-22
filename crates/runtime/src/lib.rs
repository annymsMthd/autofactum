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
