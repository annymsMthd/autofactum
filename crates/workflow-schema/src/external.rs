use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use jsonschema::validator_for;
use serde::{Deserialize, Serialize, Serializer, ser::SerializeMap};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const WORKFLOW_API_VERSION: &str = "autofactum.dev/v1alpha1";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    #[serde(rename = "apiVersion")]
    pub api_version: String,
    pub kind: String,
    pub metadata: WorkflowMetadata,
    pub spec: WorkflowSpec,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowMetadata {
    pub name: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub annotations: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowSpec {
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub inputs: BTreeMap<String, WorkflowInput>,
    pub nodes: Vec<WorkflowNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowInput {
    #[serde(rename = "type")]
    pub kind: InputType,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub default: Option<Value>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InputType {
    String,
    Integer,
    Number,
    Boolean,
    Object,
    Array,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowNode {
    pub id: String,
    pub machine: String,
    #[serde(default)]
    pub needs: Vec<String>,
    #[serde(default)]
    pub prompt: Option<ContentSource>,
    #[serde(default)]
    pub script: Option<ScriptSpec>,
    pub output: OutputSpec,
    #[serde(default)]
    pub approval: Option<WorkflowApproval>,
    #[serde(default, rename = "timeoutSeconds")]
    pub timeout_seconds: Option<u64>,
    #[serde(default)]
    pub retry: Option<RetrySpec>,
    #[serde(default)]
    pub with: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum ContentSource {
    Inline { inline: String },
    File { file: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScriptSpec {
    pub source: ContentSource,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default, rename = "workingDirectory")]
    pub working_directory: Option<String>,
    #[serde(default = "default_workspace_access", rename = "workspaceAccess")]
    pub workspace_access: WorkspaceAccess,
    #[serde(default = "default_network")]
    pub network: ScriptNetwork,
}

fn default_workspace_access() -> WorkspaceAccess {
    WorkspaceAccess::ReadOnly
}

fn default_network() -> ScriptNetwork {
    ScriptNetwork::None
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WorkspaceAccess {
    ReadOnly,
    ReadWrite,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScriptNetwork {
    None,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputSpec {
    #[serde(default)]
    pub description: Option<String>,
    pub schema: SchemaSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum SchemaSource {
    Inline { inline: Value },
    File { file: String },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowApproval {
    pub policy: String,
    #[serde(default = "default_required_approvals", rename = "requiredApprovals")]
    pub required_approvals: u32,
    #[serde(default, rename = "requireStatusChecks")]
    pub require_status_checks: bool,
    #[serde(default, rename = "allowDraft")]
    pub allow_draft: bool,
}

const fn default_required_approvals() -> u32 {
    1
}

impl Serialize for WorkflowApproval {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let pull_request_gate = self.policy == "github.pull-request-review";
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("policy", &self.policy)?;
        if pull_request_gate || self.required_approvals != default_required_approvals() {
            map.serialize_entry("requiredApprovals", &self.required_approvals)?;
        }
        if pull_request_gate || self.require_status_checks {
            map.serialize_entry("requireStatusChecks", &self.require_status_checks)?;
        }
        if pull_request_gate || self.allow_draft {
            map.serialize_entry("allowDraft", &self.allow_draft)?;
        }
        map.end()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetrySpec {
    #[serde(rename = "maxAttempts")]
    pub max_attempts: u32,
    #[serde(default, rename = "backoffSeconds")]
    pub backoff_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowBundle {
    pub workflow: Workflow,
    pub files: BTreeMap<String, String>,
    pub source: WorkflowSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowSource {
    pub repository: String,
    pub commit: String,
    pub path: String,
}

impl WorkflowBundle {
    pub fn parse(
        yaml: &str,
        files: BTreeMap<String, String>,
        source: WorkflowSource,
    ) -> Result<Self, WorkflowContractError> {
        let workflow: Workflow = serde_yaml::from_str(yaml)?;
        let bundle = Self {
            workflow,
            files,
            source,
        };
        bundle.validate()?;
        Ok(bundle)
    }

    pub fn validate(&self) -> Result<(), WorkflowContractError> {
        if self.workflow.api_version != WORKFLOW_API_VERSION || self.workflow.kind != "Workflow" {
            return Err(WorkflowContractError::UnsupportedVersion);
        }
        if self.workflow.spec.nodes.is_empty() {
            return Err(WorkflowContractError::EmptyWorkflow);
        }
        let mut ids = HashSet::new();
        for node in &self.workflow.spec.nodes {
            if !ids.insert(node.id.as_str()) {
                return Err(WorkflowContractError::DuplicateNode(node.id.clone()));
            }
            if node.machine.starts_with("script.") != node.script.is_some() {
                return Err(WorkflowContractError::InvalidScriptMachine(node.id.clone()));
            }
            if let Some(approval) = &node.approval
                && approval.policy == "github.pull-request-review"
                && (node.machine != "github.pull-request" || approval.required_approvals == 0)
            {
                return Err(WorkflowContractError::InvalidApproval(node.id.clone()));
            }
            self.output_schema(node)?;
            if let Some(prompt) = &node.prompt {
                self.content(prompt)?;
            }
            if let Some(script) = &node.script {
                self.content(&script.source)?;
            }
        }
        for node in &self.workflow.spec.nodes {
            for dependency in &node.needs {
                if !ids.contains(dependency.as_str()) {
                    return Err(WorkflowContractError::UnknownDependency {
                        node: node.id.clone(),
                        dependency: dependency.clone(),
                    });
                }
            }
        }
        let by_id: HashMap<&str, &WorkflowNode> = self
            .workflow
            .spec
            .nodes
            .iter()
            .map(|node| (node.id.as_str(), node))
            .collect();
        let mut visiting = HashSet::new();
        let mut visited = HashSet::new();
        fn visit<'a>(
            id: &'a str,
            by_id: &HashMap<&'a str, &'a WorkflowNode>,
            visiting: &mut HashSet<&'a str>,
            visited: &mut HashSet<&'a str>,
        ) -> Result<(), WorkflowContractError> {
            if !visiting.insert(id) {
                return Err(WorkflowContractError::Cycle(id.to_owned()));
            }
            if visited.contains(id) {
                visiting.remove(id);
                return Ok(());
            }
            for dependency in &by_id[id].needs {
                visit(dependency, by_id, visiting, visited)?;
            }
            visiting.remove(id);
            visited.insert(id);
            Ok(())
        }
        for id in by_id.keys() {
            visit(id, &by_id, &mut visiting, &mut visited)?;
        }
        Ok(())
    }

    pub fn referenced_files(workflow: &Workflow) -> BTreeSet<String> {
        let mut files = BTreeSet::new();
        for node in &workflow.spec.nodes {
            if let Some(ContentSource::File { file }) = &node.prompt {
                files.insert(file.clone());
            }
            if let Some(ScriptSpec {
                source: ContentSource::File { file },
                ..
            }) = &node.script
            {
                files.insert(file.clone());
            }
            if let SchemaSource::File { file } = &node.output.schema {
                files.insert(file.clone());
            }
        }
        files
    }

    pub fn content<'a>(
        &'a self,
        source: &'a ContentSource,
    ) -> Result<&'a str, WorkflowContractError> {
        match source {
            ContentSource::Inline { inline } => Ok(inline),
            ContentSource::File { file } => self
                .files
                .get(file)
                .map(String::as_str)
                .ok_or_else(|| WorkflowContractError::MissingFile(file.clone())),
        }
    }

    pub fn output_schema(&self, node: &WorkflowNode) -> Result<Value, WorkflowContractError> {
        let schema = match &node.output.schema {
            SchemaSource::Inline { inline } => inline.clone(),
            SchemaSource::File { file } => serde_json::from_str(
                self.files
                    .get(file)
                    .ok_or_else(|| WorkflowContractError::MissingFile(file.clone()))?,
            )?,
        };
        validator_for(&schema).map_err(|error| {
            WorkflowContractError::InvalidOutputSchema(node.id.clone(), error.to_string())
        })?;
        Ok(schema)
    }

    pub fn output_schema_digest(
        &self,
        node: &WorkflowNode,
    ) -> Result<[u8; 32], WorkflowContractError> {
        let schema = self.output_schema(node)?;
        Ok(Sha256::digest(serde_json::to_vec(&schema)?).into())
    }

    pub fn validate_output(
        &self,
        node: &WorkflowNode,
        output: &Value,
    ) -> Result<(), WorkflowContractError> {
        let schema = self.output_schema(node)?;
        let validator = validator_for(&schema).map_err(|error| {
            WorkflowContractError::InvalidOutputSchema(node.id.clone(), error.to_string())
        })?;
        if let Err(error) = validator.validate(output) {
            return Err(WorkflowContractError::InvalidOutput {
                node: node.id.clone(),
                error: error.to_string(),
            });
        }
        Ok(())
    }

    pub fn resolve_with(
        &self,
        node: &WorkflowNode,
        input: &Value,
        outputs: &HashMap<String, Value>,
    ) -> Result<Value, WorkflowContractError> {
        resolve_value(&node.with, input, outputs, &node.needs)
    }

    pub fn validate_input(&self, input: &Value) -> Result<(), WorkflowContractError> {
        let object = input
            .as_object()
            .ok_or(WorkflowContractError::InvalidInput(
                "input must be an object".into(),
            ))?;
        for (name, definition) in &self.workflow.spec.inputs {
            let value = object.get(name).or(definition.default.as_ref());
            if definition.required && value.is_none() {
                return Err(WorkflowContractError::InvalidInput(format!(
                    "missing required input {name}"
                )));
            }
            if let Some(value) = value {
                let valid = match definition.kind {
                    InputType::String => value.is_string(),
                    InputType::Integer => value.is_i64() || value.is_u64(),
                    InputType::Number => value.is_number(),
                    InputType::Boolean => value.is_boolean(),
                    InputType::Object => value.is_object(),
                    InputType::Array => value.is_array(),
                };
                if !valid {
                    return Err(WorkflowContractError::InvalidInput(format!(
                        "input {name} has the wrong type"
                    )));
                }
            }
        }
        Ok(())
    }
}

fn resolve_value(
    value: &Value,
    input: &Value,
    outputs: &HashMap<String, Value>,
    needs: &[String],
) -> Result<Value, WorkflowContractError> {
    match value {
        Value::String(text) if text.starts_with("${{") && text.ends_with("}}") => {
            let expression = text[3..text.len() - 2].trim();
            if let Some(name) = expression.strip_prefix("inputs.") {
                return input
                    .get(name)
                    .cloned()
                    .ok_or_else(|| WorkflowContractError::UnknownExpression(text.clone()));
            }
            if let Some(rest) = expression.strip_prefix("nodes.")
                && let Some(node_id) = rest.strip_suffix(".output")
                && needs.iter().any(|dependency| dependency == node_id)
            {
                return outputs
                    .get(node_id)
                    .cloned()
                    .ok_or_else(|| WorkflowContractError::UnknownExpression(text.clone()));
            }
            Err(WorkflowContractError::UnknownExpression(text.clone()))
        }
        Value::Array(values) => values
            .iter()
            .map(|value| resolve_value(value, input, outputs, needs))
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array),
        Value::Object(values) => values
            .iter()
            .map(|(key, value)| {
                resolve_value(value, input, outputs, needs).map(|value| (key.clone(), value))
            })
            .collect::<Result<serde_json::Map<_, _>, _>>()
            .map(Value::Object),
        _ => Ok(value.clone()),
    }
}

#[derive(Debug, Error)]
pub enum WorkflowContractError {
    #[error("workflow YAML is invalid")]
    Yaml(#[from] serde_yaml::Error),
    #[error("workflow JSON is invalid")]
    Json(#[from] serde_json::Error),
    #[error("unsupported workflow API version or kind")]
    UnsupportedVersion,
    #[error("workflow must contain at least one node")]
    EmptyWorkflow,
    #[error("duplicate node id: {0}")]
    DuplicateNode(String),
    #[error("node {node} depends on unknown node {dependency}")]
    UnknownDependency { node: String, dependency: String },
    #[error("dependency cycle includes node {0}")]
    Cycle(String),
    #[error("node {0} has an invalid script machine declaration")]
    InvalidScriptMachine(String),
    #[error("node {0} has an invalid approval policy configuration")]
    InvalidApproval(String),
    #[error("workflow bundle is missing file {0}")]
    MissingFile(String),
    #[error("node {0} output schema is invalid: {1}")]
    InvalidOutputSchema(String, String),
    #[error("node {node} output does not match its schema: {error}")]
    InvalidOutput { node: String, error: String },
    #[error("workflow input is invalid: {0}")]
    InvalidInput(String),
    #[error("unknown or unauthorized workflow expression: {0}")]
    UnknownExpression(String),
}

#[cfg(test)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use serde_json::json;

    use super::{Workflow, WorkflowApproval, WorkflowBundle, WorkflowSource};

    fn bundle() -> WorkflowBundle {
        let workflow: Workflow = serde_yaml::from_str(
            r#"
apiVersion: autofactum.dev/v1alpha1
kind: Workflow
metadata:
  name: test
spec:
  inputs:
    repository: {type: string, required: true}
  nodes:
    - id: investigate
      machine: openclaw.a2a
      output:
        schema:
          inline:
            type: object
            required: [summary]
            properties: {summary: {type: string}}
      with:
        repository: ${{ inputs.repository }}
"#,
        )
        .unwrap();
        WorkflowBundle::parse(
            &serde_yaml::to_string(&workflow).unwrap(),
            BTreeMap::new(),
            WorkflowSource {
                repository: "example/workflows".into(),
                commit: "a".repeat(40),
                path: "workflows/test.yaml".into(),
            },
        )
        .unwrap()
    }

    #[test]
    fn approval_defaults_preserve_legacy_bundle_serialization() {
        let legacy: WorkflowApproval = serde_yaml::from_str("policy: github.write").unwrap();
        assert_eq!(
            serde_json::to_value(&legacy).unwrap(),
            json!({"policy": "github.write"})
        );

        let pull_request: WorkflowApproval = serde_yaml::from_str(
            "policy: github.pull-request-review\nrequiredApprovals: 1\nrequireStatusChecks: true\nallowDraft: false\n",
        )
        .unwrap();
        assert_eq!(
            serde_json::to_value(&pull_request).unwrap(),
            json!({
                "policy": "github.pull-request-review",
                "requiredApprovals": 1,
                "requireStatusChecks": true,
                "allowDraft": false
            })
        );
    }

    #[test]
    fn validates_output_and_resolves_input() {
        let bundle = bundle();
        let node = &bundle.workflow.spec.nodes[0];
        bundle
            .validate_output(node, &json!({"summary": "ok"}))
            .unwrap();
        assert!(bundle.validate_output(node, &json!({})).is_err());
        assert_eq!(
            bundle
                .resolve_with(
                    node,
                    &json!({"repository": "example/project"}),
                    &HashMap::new(),
                )
                .unwrap(),
            json!({"repository": "example/project"})
        );
    }
}
