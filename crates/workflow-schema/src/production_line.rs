use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::Value;
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const PRODUCTION_LINE_API_VERSION: &str = "autofactum.dev/production-line/v1alpha1";
pub const NODE_CONFIG_VERSION: &str = "v1alpha1";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProductionLineDefinition {
    #[serde(rename = "apiVersion")]
    pub api_version: String,
    pub kind: String,
    pub metadata: LineMetadata,
    pub spec: ProductionLineSpec,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineMetadata {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProductionLineSpec {
    #[serde(rename = "entryNode")]
    pub entry_node: String,
    #[serde(default)]
    pub inputs: BTreeMap<String, PortType>,
    #[serde(rename = "auditPolicy")]
    pub audit_policy: AuditPolicy,
    pub nodes: Vec<LineNode>,
    pub edges: Vec<Edge>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LineNode {
    pub id: String,
    #[serde(rename = "type")]
    pub node_type: String,
    #[serde(rename = "configVersion")]
    pub config_version: String,
    #[serde(default)]
    pub inputs: BTreeMap<String, InputMapping>,
    #[serde(default)]
    pub outputs: BTreeMap<String, PortType>,
    #[serde(rename = "executorId")]
    pub executor_id: String,
    #[serde(rename = "designerId")]
    pub designer_id: String,
    pub config: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PortType {
    String,
    Integer,
    Number,
    Boolean,
    Object,
    Array,
}

impl PortType {
    fn accepts(self, source: Self) -> bool {
        self == source || matches!((self, source), (Self::Number, Self::Integer))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputMapping {
    pub source: MappingSource,
    #[serde(rename = "type")]
    pub port_type: PortType,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub enum MappingSource {
    Input { name: String },
    Node { node: String, output: String },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowSelector {
    pub repository: String,
    pub path: String,
    #[serde(rename = "ref")]
    pub git_ref: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetryPolicy {
    #[serde(rename = "maxAttempts")]
    pub max_attempts: u32,
    #[serde(rename = "backoffSeconds")]
    pub backoff_seconds: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuditMode {
    Blocking,
    Advisory,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuditPolicy {
    pub enabled: bool,
    #[serde(default)]
    pub workflow: Option<WorkflowSelector>,
    #[serde(default)]
    pub mode: Option<AuditMode>,
    #[serde(rename = "improvementCycleLimit")]
    pub improvement_cycle_limit: u8,
    #[serde(rename = "replayRequired")]
    pub replay_required: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "lowercase", deny_unknown_fields)]
pub enum AuditSelection {
    Inherit,
    Disabled,
    Override { policy: AuditPolicy },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowStationConfig {
    pub workflow: WorkflowSelector,
    pub retry: RetryPolicy,
    #[serde(rename = "timeoutSeconds")]
    pub timeout_seconds: u64,
    pub audit: AuditSelection,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalSubject {
    pub node: String,
    pub output: String,
    pub ordered: bool,
    #[serde(rename = "digestAlgorithm")]
    pub digest_algorithm: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewGateConfig {
    pub subject: ApprovalSubject,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkSetContract {
    #[serde(rename = "idField")]
    pub id_field: String,
    #[serde(rename = "dependenciesField")]
    pub dependencies_field: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkSetDispatcherConfig {
    #[serde(rename = "deliveryWorkflow")]
    pub delivery_workflow: WorkflowSelector,
    #[serde(rename = "replanningWorkflow")]
    pub replanning_workflow: WorkflowSelector,
    #[serde(rename = "workSet")]
    pub work_set: WorkSetContract,
    #[serde(rename = "reviewNode")]
    pub review_node: String,
    #[serde(rename = "maxReplans")]
    pub max_replans: u8,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CompletionGateConfig {
    pub subject: ApprovalSubject,
    #[serde(rename = "closeEpicAfterApproval")]
    pub close_epic_after_approval: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkItem {
    pub id: String,
    #[serde(default)]
    pub needs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkSet {
    pub items: Vec<WorkItem>,
}

impl WorkSet {
    pub fn validate(&self) -> Result<(), ProductionLineError> {
        let ids: BTreeSet<&str> = self.items.iter().map(|item| item.id.as_str()).collect();
        if ids.len() != self.items.len() {
            return Err(ProductionLineError::InvalidWorkSet(
                "duplicate work item".into(),
            ));
        }
        let by_id: HashMap<&str, &WorkItem> = self
            .items
            .iter()
            .map(|item| (item.id.as_str(), item))
            .collect();
        for item in &self.items {
            for dependency in &item.needs {
                if dependency == &item.id || !ids.contains(dependency.as_str()) {
                    return Err(ProductionLineError::InvalidWorkSet(format!(
                        "invalid dependency {dependency} for {}",
                        item.id
                    )));
                }
            }
        }
        detect_cycle(by_id.keys().copied(), |id| {
            by_id[id].needs.iter().map(String::as_str).collect()
        })
        .map_err(|id| ProductionLineError::InvalidWorkSet(format!("cycle at {id}")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProductionLineRun {
    pub id: String,
    #[serde(rename = "lineDigest")]
    pub line_digest: String,
    pub input: Value,
}

#[derive(Debug, Clone)]
pub struct LineDraft {
    definition: ProductionLineDefinition,
}

impl LineDraft {
    pub fn parse(json: &str) -> Result<Self, ProductionLineError> {
        let definition = serde_json::from_str(json)
            .map_err(|error| ProductionLineError::InvalidJson(error.to_string()))?;
        Ok(Self { definition })
    }

    #[must_use]
    pub const fn definition(&self) -> &ProductionLineDefinition {
        &self.definition
    }

    pub fn definition_mut(&mut self) -> &mut ProductionLineDefinition {
        &mut self.definition
    }

    pub fn validate(&self) -> Result<(), ProductionLineError> {
        self.definition.validate()
    }

    pub fn publish(self) -> Result<PublishedLineVersion, ProductionLineError> {
        self.validate()?;
        let canonical = canonical_json(
            &serde_json::to_value(&self.definition)
                .map_err(|error| ProductionLineError::InvalidJson(error.to_string()))?,
        );
        let bytes = serde_json::to_vec(&canonical)
            .map_err(|error| ProductionLineError::InvalidJson(error.to_string()))?;
        let digest = Sha256::digest(&bytes).into();
        Ok(PublishedLineVersion {
            definition: self.definition,
            bytes,
            digest,
        })
    }
}

#[derive(Debug, Clone)]
pub struct PublishedLineVersion {
    definition: ProductionLineDefinition,
    bytes: Vec<u8>,
    digest: [u8; 32],
}

impl PublishedLineVersion {
    #[must_use]
    pub const fn definition(&self) -> &ProductionLineDefinition {
        &self.definition
    }

    #[must_use]
    pub fn canonical_json(&self) -> &[u8] {
        &self.bytes
    }

    #[must_use]
    pub const fn content_digest(&self) -> [u8; 32] {
        self.digest
    }
}

impl ProductionLineDefinition {
    pub fn validate(&self) -> Result<(), ProductionLineError> {
        if self.api_version != PRODUCTION_LINE_API_VERSION || self.kind != "ProductionLine" {
            return Err(ProductionLineError::UnsupportedVersion);
        }
        if self.metadata.name.trim().is_empty() || self.spec.nodes.is_empty() {
            return Err(ProductionLineError::InvalidDefinition(
                "empty name or graph".into(),
            ));
        }
        validate_audit(&self.spec.audit_policy)?;
        let mut nodes = HashMap::new();
        for node in &self.spec.nodes {
            if node.id.is_empty() || nodes.insert(node.id.as_str(), node).is_some() {
                return Err(ProductionLineError::DuplicateNode(node.id.clone()));
            }
            validate_node(node, &self.spec.audit_policy)?;
        }
        if !nodes.contains_key(self.spec.entry_node.as_str()) {
            return Err(ProductionLineError::DanglingReference(
                self.spec.entry_node.clone(),
            ));
        }
        let mut adjacency: HashMap<&str, Vec<&str>> =
            nodes.keys().copied().map(|id| (id, Vec::new())).collect();
        let edge_set: BTreeSet<(&str, &str)> = self
            .spec
            .edges
            .iter()
            .map(|edge| (edge.from.as_str(), edge.to.as_str()))
            .collect();
        for edge in &self.spec.edges {
            if !nodes.contains_key(edge.from.as_str()) || !nodes.contains_key(edge.to.as_str()) {
                return Err(ProductionLineError::DanglingReference(format!(
                    "{} -> {}",
                    edge.from, edge.to
                )));
            }
            adjacency
                .get_mut(edge.from.as_str())
                .unwrap()
                .push(&edge.to);
        }
        detect_cycle(nodes.keys().copied(), |id| adjacency[id].clone())
            .map_err(ProductionLineError::GraphCycle)?;
        let mut reached = HashSet::new();
        let mut queue = VecDeque::from([self.spec.entry_node.as_str()]);
        while let Some(id) = queue.pop_front() {
            if reached.insert(id) {
                queue.extend(adjacency[id].iter().copied());
            }
        }
        if let Some(id) = nodes.keys().find(|id| !reached.contains(**id)) {
            return Err(ProductionLineError::UnreachableNode((*id).to_owned()));
        }
        for node in &self.spec.nodes {
            for mapping in node.inputs.values() {
                let source_type = match &mapping.source {
                    MappingSource::Input { name } => *self
                        .spec
                        .inputs
                        .get(name)
                        .ok_or_else(|| ProductionLineError::DanglingReference(name.clone()))?,
                    MappingSource::Node {
                        node: source,
                        output,
                    } => {
                        if !edge_set.contains(&(source.as_str(), node.id.as_str())) {
                            return Err(ProductionLineError::DanglingReference(format!(
                                "mapping {source} -> {} has no edge",
                                node.id
                            )));
                        }
                        *nodes
                            .get(source.as_str())
                            .and_then(|source| source.outputs.get(output))
                            .ok_or_else(|| {
                                ProductionLineError::DanglingReference(format!("{source}.{output}"))
                            })?
                    }
                };
                if !mapping.port_type.accepts(source_type) {
                    return Err(ProductionLineError::IncompatibleMapping(node.id.clone()));
                }
            }
            validate_config_references(node, &nodes)?;
        }
        Ok(())
    }
}

fn validate_node(node: &LineNode, default_audit: &AuditPolicy) -> Result<(), ProductionLineError> {
    if node.config_version != NODE_CONFIG_VERSION
        || node.executor_id.trim().is_empty()
        || node.designer_id.trim().is_empty()
    {
        return Err(ProductionLineError::UnsupportedNode(node.id.clone()));
    }
    match node.node_type.as_str() {
        "workflow.station" => {
            let config: WorkflowStationConfig = config(node)?;
            validate_selector(&config.workflow)?;
            if config.retry.max_attempts == 0 || config.timeout_seconds == 0 {
                return Err(ProductionLineError::InvalidNodeConfiguration(
                    node.id.clone(),
                ));
            }
            let audit = match &config.audit {
                AuditSelection::Inherit => Some(default_audit),
                AuditSelection::Disabled => None,
                AuditSelection::Override { policy } => {
                    validate_audit(policy)?;
                    Some(policy)
                }
            };
            if audit.and_then(|policy| policy.workflow.as_ref()) == Some(&config.workflow) {
                return Err(ProductionLineError::RecursiveAudit(node.id.clone()));
            }
        }
        "gate.exact-content-review" => {
            validate_subject(&config::<ReviewGateConfig>(node)?.subject)?
        }
        "work-set.dependency-dispatcher" => {
            let config: WorkSetDispatcherConfig = config(node)?;
            validate_selector(&config.delivery_workflow)?;
            validate_selector(&config.replanning_workflow)?;
            if config.work_set.id_field.is_empty()
                || config.work_set.dependencies_field.is_empty()
                || config.max_replans > 1
            {
                return Err(ProductionLineError::InvalidNodeConfiguration(
                    node.id.clone(),
                ));
            }
        }
        "gate.completion" => validate_subject(&config::<CompletionGateConfig>(node)?.subject)?,
        _ => return Err(ProductionLineError::UnsupportedNode(node.id.clone())),
    }
    Ok(())
}

fn validate_config_references(
    node: &LineNode,
    nodes: &HashMap<&str, &LineNode>,
) -> Result<(), ProductionLineError> {
    let subject = match node.node_type.as_str() {
        "gate.exact-content-review" => Some(config::<ReviewGateConfig>(node)?.subject),
        "gate.completion" => Some(config::<CompletionGateConfig>(node)?.subject),
        "work-set.dependency-dispatcher" => {
            let dispatcher: WorkSetDispatcherConfig = config(node)?;
            if !nodes.contains_key(dispatcher.review_node.as_str()) {
                return Err(ProductionLineError::DanglingReference(
                    dispatcher.review_node,
                ));
            }
            None
        }
        _ => None,
    };
    if let Some(subject) = subject
        && nodes
            .get(subject.node.as_str())
            .and_then(|source| source.outputs.get(&subject.output))
            .is_none()
    {
        return Err(ProductionLineError::DanglingReference(format!(
            "{}.{}",
            subject.node, subject.output
        )));
    }
    Ok(())
}

fn config<T: DeserializeOwned>(node: &LineNode) -> Result<T, ProductionLineError> {
    serde_json::from_value(node.config.clone())
        .map_err(|_| ProductionLineError::InvalidNodeConfiguration(node.id.clone()))
}

fn validate_subject(subject: &ApprovalSubject) -> Result<(), ProductionLineError> {
    if subject.node.is_empty()
        || subject.output.is_empty()
        || !subject.ordered
        || subject.digest_algorithm != "sha256"
    {
        return Err(ProductionLineError::InvalidApprovalSubject);
    }
    Ok(())
}

fn validate_audit(policy: &AuditPolicy) -> Result<(), ProductionLineError> {
    if policy.enabled {
        let workflow = policy
            .workflow
            .as_ref()
            .ok_or(ProductionLineError::InvalidAuditPolicy)?;
        validate_selector(workflow)?;
        if policy.mode.is_none() || policy.improvement_cycle_limit != 1 || !policy.replay_required {
            return Err(ProductionLineError::InvalidAuditPolicy);
        }
    } else if policy.workflow.is_some()
        || policy.mode.is_some()
        || policy.improvement_cycle_limit != 0
        || policy.replay_required
    {
        return Err(ProductionLineError::InvalidAuditPolicy);
    }
    Ok(())
}

fn validate_selector(selector: &WorkflowSelector) -> Result<(), ProductionLineError> {
    let repository_parts: Vec<_> = selector.repository.split('/').collect();
    let path_valid = !selector.path.is_empty()
        && !selector.path.starts_with('/')
        && selector
            .path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..");
    let git_ref = selector.git_ref.trim();
    let resolved_sha = matches!(git_ref.len(), 40 | 64)
        && git_ref
            .chars()
            .all(|character| character.is_ascii_hexdigit());
    if repository_parts.len() != 2
        || repository_parts.iter().any(|part| part.is_empty())
        || !path_valid
        || git_ref.is_empty()
        || resolved_sha
    {
        return Err(ProductionLineError::InvalidWorkflowSelector);
    }
    Ok(())
}

fn detect_cycle<'a, I, F>(ids: I, mut dependencies: F) -> Result<(), String>
where
    I: IntoIterator<Item = &'a str>,
    F: FnMut(&'a str) -> Vec<&'a str>,
{
    fn visit<'a, F>(
        id: &'a str,
        visiting: &mut HashSet<&'a str>,
        visited: &mut HashSet<&'a str>,
        dependencies: &mut F,
    ) -> Result<(), String>
    where
        F: FnMut(&'a str) -> Vec<&'a str>,
    {
        if visited.contains(id) {
            return Ok(());
        }
        if !visiting.insert(id) {
            return Err(id.to_owned());
        }
        for dependency in dependencies(id) {
            visit(dependency, visiting, visited, dependencies)?;
        }
        visiting.remove(id);
        visited.insert(id);
        Ok(())
    }
    let mut visiting = HashSet::new();
    let mut visited = HashSet::new();
    for id in ids {
        visit(id, &mut visiting, &mut visited, &mut dependencies)?;
    }
    Ok(())
}

fn canonical_json(value: &Value) -> Value {
    match value {
        Value::Array(values) => Value::Array(values.iter().map(canonical_json).collect()),
        Value::Object(values) => {
            let sorted: BTreeMap<_, _> = values
                .iter()
                .map(|(key, value)| (key.clone(), canonical_json(value)))
                .collect();
            Value::Object(sorted.into_iter().collect())
        }
        _ => value.clone(),
    }
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProductionLineError {
    #[error("production line JSON is invalid: {0}")]
    InvalidJson(String),
    #[error("unsupported production line version or kind")]
    UnsupportedVersion,
    #[error("invalid production line: {0}")]
    InvalidDefinition(String),
    #[error("duplicate node id: {0}")]
    DuplicateNode(String),
    #[error("unsupported node type or configuration version: {0}")]
    UnsupportedNode(String),
    #[error("invalid node configuration: {0}")]
    InvalidNodeConfiguration(String),
    #[error("dangling reference: {0}")]
    DanglingReference(String),
    #[error("incompatible mapping on node: {0}")]
    IncompatibleMapping(String),
    #[error("graph cycle includes node: {0}")]
    GraphCycle(String),
    #[error("unreachable node: {0}")]
    UnreachableNode(String),
    #[error("invalid workflow selector")]
    InvalidWorkflowSelector,
    #[error("invalid exact-content approval subject")]
    InvalidApprovalSubject,
    #[error("invalid audit policy")]
    InvalidAuditPolicy,
    #[error("audit recursively invokes station: {0}")]
    RecursiveAudit(String),
    #[error("invalid work set: {0}")]
    InvalidWorkSet(String),
}
