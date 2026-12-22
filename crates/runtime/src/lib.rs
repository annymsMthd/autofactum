use autofactum_workflow_schema::Node;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum MachineError {
    #[error("machine execution failed: {0}")]
    Execution(String),
}

pub trait Machine: Send + Sync {
    fn kind(&self) -> &'static str;

    fn execute(
        &self,
        node: &Node,
        input: &serde_json::Value,
    ) -> Result<serde_json::Value, MachineError>;
}

#[derive(Debug, Default)]
pub struct FixtureMachine;

impl Machine for FixtureMachine {
    fn kind(&self) -> &'static str {
        "fixture.echo"
    }

    fn execute(
        &self,
        node: &Node,
        input: &serde_json::Value,
    ) -> Result<serde_json::Value, MachineError> {
        Ok(serde_json::json!({
            "node": node.id,
            "input": input,
            "configuration": node.with,
        }))
    }
}

#[cfg(test)]
mod tests {
    use autofactum_workflow_schema::Node;
    use serde_json::json;

    use super::{FixtureMachine, Machine};

    #[test]
    fn fixture_machine_is_deterministic() {
        let node = Node {
            id: "investigate".into(),
            machine: "fixture.echo".into(),
            needs: vec![],
            approval: None,
            with: json!({"repository": "fixture/a"}),
        };
        let machine = FixtureMachine;

        assert_eq!(
            machine
                .execute(&node, &json!({"proposal": "add audit"}))
                .unwrap(),
            machine
                .execute(&node, &json!({"proposal": "add audit"}))
                .unwrap()
        );
    }
}
