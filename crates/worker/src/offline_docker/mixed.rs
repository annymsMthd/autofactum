//! Verification of the two results of a single operator-isolated attempt.
use super::*;

const POLICY: &[u8] = include_bytes!("../../../script-runner/src/rust-sql-handoff-v1.json");

pub(super) fn policy_sha256() -> String {
    format!("{:x}", Sha256::digest(POLICY))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Evidence {
    rust: Validation,
    sql: Validation,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Validation {
    version: String,
    status: String,
    commit: String,
    tree_sha: String,
    profile_sha256: String,
    suite_sha256: String,
    history_sha256: String,
    command_sha256: String,
    memory_peak_bytes: u64,
    validator_memory_peak_bytes: u64,
    postgres_memory_peak_bytes: u64,
    pids_peak: u64,
    validator_pids_peak: u64,
    postgres_pids_peak: u64,
    cpu_throttled: u64,
    oom_kills: u64,
    seconds: f64,
    trusted_commit: Option<String>,
    trusted_tree_sha: Option<String>,
    fixture_checks: Option<Vec<String>>,
    disposable_databases_remaining: Option<u64>,
    generated_fixture_sha256: Option<String>,
}

impl Validation {
    fn matches(&self, grant: &OfflineDockerGrant, policy: &serde_json::Value, kind: &str) -> bool {
        let pinned = &policy[kind];
        self.version == format!("{kind}-validation-v1")
            && self.status == "passed"
            && self.tree_sha == grant.candidate.tree_sha()
            && hex(&self.commit, 40)
            && pinned["profile"] == self.profile_sha256
            && pinned["suite"] == self.suite_sha256
            && pinned["command"] == self.command_sha256
            && hex(&self.history_sha256, 64)
            && (1..=8_589_934_592).contains(&self.validator_memory_peak_bytes)
            && (1..=1_073_741_824).contains(&self.postgres_memory_peak_bytes)
            && self.memory_peak_bytes
                == self.validator_memory_peak_bytes + self.postgres_memory_peak_bytes
            && (1..=384).contains(&self.validator_pids_peak)
            && (1..=128).contains(&self.postgres_pids_peak)
            && self.pids_peak == self.validator_pids_peak + self.postgres_pids_peak
            && self.cpu_throttled <= u32::MAX.into()
            && self.oom_kills == 0
            && (0.0..=900.0).contains(&self.seconds)
    }
}

impl Evidence {
    pub(super) fn matches(&self, grant: &OfflineDockerGrant) -> bool {
        let policy: serde_json::Value = serde_json::from_slice(POLICY).expect("embedded policy");
        grant.profile.name == OfflineDockerProfile::RustSql
            && self.rust.matches(grant, &policy, "rust")
            && self.sql.matches(grant, &policy, "sql")
            && grant.mixed_commit.as_ref() == Some(&self.rust.commit)
            && self.rust.commit == self.sql.commit
            && self.rust.history_sha256 == self.sql.history_sha256
            && self.rust.trusted_commit.is_none()
            && self.rust.trusted_tree_sha.is_none()
            && self.rust.fixture_checks.is_none()
            && self.rust.disposable_databases_remaining.is_none()
            && self.sql.trusted_commit.as_deref() == policy["trustedCommit"].as_str()
            && self.sql.trusted_tree_sha.as_deref() == policy["trustedTree"].as_str()
            && self.sql.fixture_checks.as_deref().is_some_and(|checks| {
                checks
                    == [
                        "fresh",
                        "populated-upgrade",
                        "same-database-repeat",
                        "rollback",
                    ]
            })
            && self.sql.disposable_databases_remaining == Some(1)
            && self
                .sql
                .generated_fixture_sha256
                .as_deref()
                .is_some_and(|digest| hex(digest, 64))
            && self.rust.generated_fixture_sha256.is_none()
    }
}
