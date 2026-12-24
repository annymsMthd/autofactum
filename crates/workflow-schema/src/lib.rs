mod artifacts;
mod external;
mod node_contracts;
mod production_line;

pub use artifacts::*;
pub use external::*;
pub use node_contracts::*;
pub use production_line::*;

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Blueprint {
    pub api_version: String,
    pub name: String,
    pub nodes: Vec<Node>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub id: String,
    pub machine: String,
    #[serde(default)]
    pub needs: Vec<String>,
    #[serde(default)]
    pub approval: Option<Approval>,
    #[serde(default)]
    pub with: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub policy: String,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ValidationError {
    #[error("unsupported api version: {0}")]
    UnsupportedVersion(String),
    #[error("blueprint must contain at least one node")]
    Empty,
    #[error("duplicate node id: {0}")]
    DuplicateNode(String),
    #[error("node {node} depends on unknown node {dependency}")]
    UnknownDependency { node: String, dependency: String },
    #[error("node {node} has invalid contract configuration: {error}")]
    InvalidNodeContract { node: String, error: String },
}

impl Blueprint {
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.api_version != "autofactum.dev/v1alpha1" {
            return Err(ValidationError::UnsupportedVersion(
                self.api_version.clone(),
            ));
        }
        if self.nodes.is_empty() {
            return Err(ValidationError::Empty);
        }

        let mut ids = HashSet::new();
        for node in &self.nodes {
            if !ids.insert(node.id.as_str()) {
                return Err(ValidationError::DuplicateNode(node.id.clone()));
            }
            validate_registered_node(&node.machine, &node.with).map_err(|error| {
                ValidationError::InvalidNodeContract {
                    node: node.id.clone(),
                    error: error.to_string(),
                }
            })?;
        }
        for node in &self.nodes {
            for dependency in &node.needs {
                if !ids.contains(dependency.as_str()) {
                    return Err(ValidationError::UnknownDependency {
                        node: node.id.clone(),
                        dependency: dependency.clone(),
                    });
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Blueprint, ValidationError};

    #[test]
    fn example_blueprint_is_valid() {
        let blueprint: Blueprint =
            serde_json::from_str(include_str!("../../../examples/investigation-to-spec.json"))
                .expect("example parses");
        assert_eq!(blueprint.validate(), Ok(()));
    }

    #[test]
    fn rejects_unknown_dependencies() {
        let blueprint: Blueprint = serde_json::from_value(serde_json::json!({
            "api_version": "autofactum.dev/v1alpha1",
            "name": "broken",
            "nodes": [{"id": "finish", "machine": "fixture.finish", "needs": ["missing"]}]
        }))
        .expect("fixture parses");

        assert_eq!(
            blueprint.validate(),
            Err(ValidationError::UnknownDependency {
                node: "finish".into(),
                dependency: "missing".into(),
            })
        );
    }

    #[test]
    fn validates_registered_node_configuration() {
        let blueprint: Blueprint = serde_json::from_value(serde_json::json!({
            "api_version": "autofactum.dev/v1alpha1",
            "name": "approval",
            "nodes": [{
                "id": "notify",
                "machine": "discord.message",
                "with": {
                    "contractVersion": "autofactum.dev/v1alpha1",
                    "connection": "production-discord",
                    "guildId": "123",
                    "channelId": "456",
                    "content": "Approval requested"
                }
            }]
        }))
        .unwrap();
        assert_eq!(blueprint.validate(), Ok(()));
    }
}
