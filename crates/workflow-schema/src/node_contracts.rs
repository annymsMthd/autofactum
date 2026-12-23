use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;

pub const NODE_CONTRACT_VERSION: &str = "autofactum.dev/v1alpha1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisteredNodeContract {
    DiscordMessageV1Alpha1,
    HumanApprovalV1Alpha1,
    GithubMergeV1Alpha1,
}

#[must_use]
pub fn registered_node_contract(machine: &str) -> Option<RegisteredNodeContract> {
    match machine {
        "discord.message" => Some(RegisteredNodeContract::DiscordMessageV1Alpha1),
        "gate.human-approval" => Some(RegisteredNodeContract::HumanApprovalV1Alpha1),
        "github.merge" => Some(RegisteredNodeContract::GithubMergeV1Alpha1),
        _ => None,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DiscordMessageConfig {
    pub contract_version: String,
    pub connection: String,
    pub guild_id: String,
    pub channel_id: String,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub reply_to_message_id: Option<String>,
    pub content: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HumanApprovalAdapter {
    Discord,
    Github,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct DiscordApprovalScope {
    pub connection: String,
    pub guild_id: String,
    pub channel_id: String,
    #[serde(default)]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct HumanApprovalConfig {
    pub contract_version: String,
    pub policy_version: String,
    pub adapters: Vec<HumanApprovalAdapter>,
    #[serde(default = "one")]
    pub required_approvals: u32,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub pull_request_number: Option<u64>,
    #[serde(default)]
    pub expected_head_sha: Option<String>,
    pub action_sha256: String,
    #[serde(default)]
    pub discord: Option<DiscordApprovalScope>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct GithubMergeConfig {
    pub contract_version: String,
    pub repository: String,
    pub pull_request_number: u64,
    pub expected_head_sha: String,
    pub approval_node_id: String,
    #[serde(default)]
    pub required_checks: Vec<String>,
    #[serde(default)]
    pub require_status_checks: bool,
    #[serde(default)]
    pub allow_draft: bool,
}

const fn one() -> u32 {
    1
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum NodeContractError {
    #[error("node contract configuration is invalid: {0}")]
    InvalidJson(String),
    #[error("unsupported node contract version: {0}")]
    UnsupportedVersion(String),
    #[error("node contract field {0} is invalid")]
    InvalidField(&'static str),
    #[error("Discord approval adapter requires a Discord scope")]
    MissingDiscordScope,
    #[error("approval adapters must be unique")]
    DuplicateAdapter,
}

pub fn validate_registered_node(machine: &str, config: &Value) -> Result<(), NodeContractError> {
    match registered_node_contract(machine) {
        Some(RegisteredNodeContract::DiscordMessageV1Alpha1) => {
            validate_discord_message(serde_json::from_value(config.clone()).map_err(json_error)?)
        }
        Some(RegisteredNodeContract::HumanApprovalV1Alpha1) => {
            validate_human_approval(serde_json::from_value(config.clone()).map_err(json_error)?)
        }
        Some(RegisteredNodeContract::GithubMergeV1Alpha1) => {
            validate_github_merge(serde_json::from_value(config.clone()).map_err(json_error)?)
        }
        None => Ok(()),
    }
}

fn validate_discord_message(config: DiscordMessageConfig) -> Result<(), NodeContractError> {
    version(&config.contract_version)?;
    connection(&config.connection)?;
    snowflake(&config.guild_id, "guildId")?;
    snowflake(&config.channel_id, "channelId")?;
    optional_snowflake(config.thread_id.as_deref(), "threadId")?;
    optional_snowflake(config.reply_to_message_id.as_deref(), "replyToMessageId")?;
    if config.content.is_empty() || config.content.chars().count() > 2_000 {
        return Err(NodeContractError::InvalidField("content"));
    }
    Ok(())
}

fn validate_human_approval(config: HumanApprovalConfig) -> Result<(), NodeContractError> {
    version(&config.contract_version)?;
    nonempty(&config.policy_version, "policyVersion")?;
    digest(&config.action_sha256, "actionSha256")?;
    if config.required_approvals == 0 || config.adapters.is_empty() {
        return Err(NodeContractError::InvalidField("requiredApprovals"));
    }
    let adapters = config.adapters.iter().copied().collect::<BTreeSet<_>>();
    if adapters.len() != config.adapters.len() {
        return Err(NodeContractError::DuplicateAdapter);
    }
    if adapters.contains(&HumanApprovalAdapter::Discord) && config.discord.is_none() {
        return Err(NodeContractError::MissingDiscordScope);
    }
    if let Some(scope) = config.discord {
        connection(&scope.connection)?;
        snowflake(&scope.guild_id, "discord.guildId")?;
        snowflake(&scope.channel_id, "discord.channelId")?;
        optional_snowflake(scope.thread_id.as_deref(), "discord.threadId")?;
    }
    validate_pull_request_binding(
        config.repository.as_deref(),
        config.pull_request_number,
        config.expected_head_sha.as_deref(),
    )
}

fn validate_github_merge(config: GithubMergeConfig) -> Result<(), NodeContractError> {
    version(&config.contract_version)?;
    repository(&config.repository)?;
    if config.pull_request_number == 0 {
        return Err(NodeContractError::InvalidField("pullRequestNumber"));
    }
    sha(&config.expected_head_sha, "expectedHeadSha")?;
    nonempty(&config.approval_node_id, "approvalNodeId")?;
    if config.allow_draft {
        return Err(NodeContractError::InvalidField("allowDraft"));
    }
    let required_checks = config
        .required_checks
        .iter()
        .map(|check| check.trim())
        .collect::<BTreeSet<_>>();
    if required_checks.len() != config.required_checks.len()
        || required_checks.iter().any(|check| check.is_empty())
    {
        return Err(NodeContractError::InvalidField("requiredChecks"));
    }
    if config.require_status_checks && required_checks.is_empty() {
        return Err(NodeContractError::InvalidField("requiredChecks"));
    }
    Ok(())
}

fn validate_pull_request_binding(
    repository_value: Option<&str>,
    number: Option<u64>,
    head: Option<&str>,
) -> Result<(), NodeContractError> {
    match (repository_value, number, head) {
        (None, None, None) => Ok(()),
        (Some(repository_value), Some(number), Some(head)) if number > 0 => {
            repository(repository_value)?;
            sha(head, "expectedHeadSha")
        }
        _ => Err(NodeContractError::InvalidField("pullRequestBinding")),
    }
}

fn version(value: &str) -> Result<(), NodeContractError> {
    if value == NODE_CONTRACT_VERSION {
        Ok(())
    } else {
        Err(NodeContractError::UnsupportedVersion(value.into()))
    }
}

fn connection(value: &str) -> Result<(), NodeContractError> {
    let mut bytes = value.bytes();
    if !(1..=64).contains(&value.len())
        || !bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphanumeric())
        || !bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        Err(NodeContractError::InvalidField("connection"))
    } else {
        Ok(())
    }
}

fn repository(value: &str) -> Result<(), NodeContractError> {
    let parts = value.split('/').collect::<Vec<_>>();
    if parts.len() == 2
        && parts.iter().all(|part| !part.is_empty())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_/".contains(&byte))
    {
        Ok(())
    } else {
        Err(NodeContractError::InvalidField("repository"))
    }
}

fn nonempty(value: &str, field: &'static str) -> Result<(), NodeContractError> {
    if value.trim().is_empty() {
        Err(NodeContractError::InvalidField(field))
    } else {
        Ok(())
    }
}

fn snowflake(value: &str, field: &'static str) -> Result<(), NodeContractError> {
    if (1..=20).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_digit()) {
        Ok(())
    } else {
        Err(NodeContractError::InvalidField(field))
    }
}

fn optional_snowflake(value: Option<&str>, field: &'static str) -> Result<(), NodeContractError> {
    value.map_or(Ok(()), |value| snowflake(value, field))
}

fn sha(value: &str, field: &'static str) -> Result<(), NodeContractError> {
    if value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(NodeContractError::InvalidField(field))
    }
}

fn digest(value: &str, field: &'static str) -> Result<(), NodeContractError> {
    if value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(NodeContractError::InvalidField(field))
    }
}

fn json_error(error: serde_json::Error) -> NodeContractError {
    NodeContractError::InvalidJson(error.to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn registers_and_validates_discord_message() {
        assert_eq!(
            registered_node_contract("discord.message"),
            Some(RegisteredNodeContract::DiscordMessageV1Alpha1)
        );
        validate_registered_node(
            "discord.message",
            &json!({
                "contractVersion": NODE_CONTRACT_VERSION,
                "connection": "production-discord",
                "guildId": "123456789",
                "channelId": "234567890",
                "threadId": "345678901",
                "content": "Run is waiting for approval"
            }),
        )
        .unwrap();
    }

    #[test]
    fn discord_content_limit_counts_unicode_characters() {
        validate_registered_node(
            "discord.message",
            &json!({
                "contractVersion": NODE_CONTRACT_VERSION,
                "connection": "production-discord",
                "guildId": "123",
                "channelId": "234",
                "content": "é".repeat(2_000)
            }),
        )
        .unwrap();
        assert_eq!(
            validate_registered_node(
                "discord.message",
                &json!({
                    "contractVersion": NODE_CONTRACT_VERSION,
                    "connection": "production-discord",
                    "guildId": "123",
                    "channelId": "234",
                    "content": "é".repeat(2_001)
                }),
            ),
            Err(NodeContractError::InvalidField("content"))
        );
    }

    #[test]
    fn rejects_credentials_unstable_destinations_and_invalid_connections() {
        assert!(matches!(
            validate_registered_node(
                "discord.message",
                &json!({
                    "contractVersion": NODE_CONTRACT_VERSION,
                    "connection": "production-discord",
                    "guildId": "123",
                    "channelId": "234",
                    "content": "hello",
                    "botToken": "must-not-be-accepted"
                }),
            ),
            Err(NodeContractError::InvalidJson(_))
        ));
        assert_eq!(
            validate_registered_node(
                "discord.message",
                &json!({
                    "contractVersion": NODE_CONTRACT_VERSION,
                    "connection": "../escape",
                    "guildId": "123",
                    "channelId": "234",
                    "content": "hello"
                }),
            ),
            Err(NodeContractError::InvalidField("connection"))
        );
        assert_eq!(
            validate_registered_node(
                "discord.message",
                &json!({
                    "contractVersion": NODE_CONTRACT_VERSION,
                    "connection": "production-discord",
                    "guildId": "guild-name",
                    "channelId": "234",
                    "content": "hello"
                }),
            ),
            Err(NodeContractError::InvalidField("guildId"))
        );
    }

    #[test]
    fn validates_human_gate_and_merge_contracts() {
        validate_registered_node(
            "gate.human-approval",
            &json!({
                "contractVersion": NODE_CONTRACT_VERSION,
                "policyVersion": "production-change/v1",
                "adapters": ["discord", "github"],
                "requiredApprovals": 1,
                "repository": "example/project",
                "pullRequestNumber": 42,
                "expectedHeadSha": "a".repeat(40),
                "actionSha256": "b".repeat(64),
                "discord": {
                    "connection": "production-discord",
                    "guildId": "123",
                    "channelId": "234",
                    "threadId": "345"
                }
            }),
        )
        .unwrap();
        validate_registered_node(
            "github.merge",
            &json!({
                "contractVersion": NODE_CONTRACT_VERSION,
                "repository": "example/project",
                "pullRequestNumber": 42,
                "expectedHeadSha": "a".repeat(40),
                "approvalNodeId": "approve"
            }),
        )
        .unwrap();
    }

    #[test]
    fn validates_exact_head_merge_contract() {
        validate_registered_node(
            "github.merge",
            &json!({
                "contractVersion": NODE_CONTRACT_VERSION,
                "repository": "example/project",
                "pullRequestNumber": 42,
                "expectedHeadSha": "a".repeat(40),
                "approvalNodeId": "approve",
                "requireStatusChecks": true,
                "requiredChecks": ["build", "postgres-tests"]
            }),
        )
        .unwrap();
    }

    #[test]
    fn merge_contract_rejects_drafts_and_ambiguous_checks() {
        let base = json!({
            "contractVersion": NODE_CONTRACT_VERSION,
            "repository": "example/project",
            "pullRequestNumber": 42,
            "expectedHeadSha": "a".repeat(40),
            "approvalNodeId": "approve"
        });
        let mut draft = base.clone();
        draft["allowDraft"] = json!(true);
        assert_eq!(
            validate_registered_node("github.merge", &draft),
            Err(NodeContractError::InvalidField("allowDraft"))
        );
        let mut duplicate = base.clone();
        duplicate["requiredChecks"] = json!(["build", "build"]);
        assert_eq!(
            validate_registered_node("github.merge", &duplicate),
            Err(NodeContractError::InvalidField("requiredChecks"))
        );
        let mut unspecified = base;
        unspecified["requireStatusChecks"] = json!(true);
        assert_eq!(
            validate_registered_node("github.merge", &unspecified),
            Err(NodeContractError::InvalidField("requiredChecks"))
        );
    }

    #[test]
    fn discord_gate_requires_exact_scope() {
        assert_eq!(
            validate_registered_node(
                "gate.human-approval",
                &json!({
                    "contractVersion": NODE_CONTRACT_VERSION,
                    "policyVersion": "production-change/v1",
                    "adapters": ["discord"],
                    "actionSha256": "b".repeat(64)
                }),
            ),
            Err(NodeContractError::MissingDiscordScope)
        );
    }
}
