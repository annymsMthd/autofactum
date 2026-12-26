//! Shared scheduler/runner catalog. A selection never supplies policy values.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CandidateProfile {
    Lightweight,
    Build,
    Browser,
    #[serde(rename = "rust-sql-v1")]
    RustSql,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct CandidateProfileIdentity {
    pub name: CandidateProfile,
    pub version: u32,
    pub policy_sha256: String,
}

impl Default for CandidateProfileIdentity {
    fn default() -> Self {
        CandidateProfile::Lightweight.identity()
    }
}

impl CandidateProfile {
    pub fn identity(self) -> CandidateProfileIdentity {
        use candidate::*;
        let policy = match self {
            Self::Lightweight => json!({
                "backend": "linux-bubblewrap-prlimit-v2",
                "tools": [BWRAP, PRLIMIT, "/usr/bin/bash", "/usr/bin/python3"],
                "address_space_bytes": ADDRESS_SPACE_BYTES,
                "file_size_bytes": FILE_SIZE_BYTES,
                "open_files": OPEN_FILES,
                "cpu_seconds": CPU_SECONDS,
                "core_bytes": 0,
                "concurrency": 1,
                "request_deadline_seconds": REQUEST_DEADLINE.as_secs(),
                "max_timeout_seconds": MAX_TIMEOUT_SECONDS,
                "max_output_bytes_per_stream": MAX_OUTPUT_BYTES,
                "max_script_bytes": MAX_SCRIPT_BYTES,
                "max_args": MAX_ARGS,
                "max_request_bytes": MAX_CANDIDATE_REQUEST_BYTES,
                "max_source_bytes": MAX_SOURCE_BYTES,
                "max_source_files": MAX_SOURCE_FILES,
            }),
            Self::Build => serde_json::from_str(include_str!("build-profile-v1.json"))
                .expect("checked-in Build trial policy"),
            Self::RustSql => serde_json::from_str(include_str!("rust-sql-handoff-v1.json"))
                .expect("checked-in Rust/SQL handoff policy"),
            Self::Browser => json!({"status": "disabled", "backend": "none"}),
        };
        let descriptor = json!({"name": self, "version": 1, "policy": policy});
        CandidateProfileIdentity {
            name: self,
            version: 1,
            policy_sha256: sha256_json(&descriptor).expect("profile descriptor serializes"),
        }
    }
}

impl CandidateProfileIdentity {
    /// Only the existing Lightweight pool has an implementation. In
    /// particular a correctly named and pinned Build request is not runnable.
    pub fn is_admitted(&self) -> bool {
        self.name == CandidateProfile::Lightweight && *self == self.name.identity()
    }
}

pub(crate) fn sha256_json(value: &impl Serialize) -> Result<String, serde_json::Error> {
    Ok(format!("{:x}", Sha256::digest(serde_json::to_vec(value)?)))
}
