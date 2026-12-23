use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::RunId;

pub const HUMAN_APPROVAL_CONTRACT_VERSION: &str = "autofactum.dev/v1alpha1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalSubject {
    pub contract_version: String,
    pub run_id: RunId,
    pub node_id: String,
    pub repository: Option<String>,
    pub pull_request_number: Option<u64>,
    pub expected_head_sha: Option<String>,
    pub action_sha256: String,
    pub policy_version: String,
}

impl ApprovalSubject {
    #[must_use]
    pub fn canonical_bytes(&self) -> Vec<u8> {
        // Struct field order is fixed by this type. The subject deliberately contains no
        // unordered maps, so serde_json produces one deterministic representation.
        serde_json::to_vec(self).expect("approval subject serialization is infallible")
    }

    #[must_use]
    pub fn digest(&self) -> [u8; 32] {
        Sha256::digest(self.canonical_bytes()).into()
    }

    #[must_use]
    pub fn digest_hex(&self) -> String {
        self.digest()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedActorRef {
    pub human_identity_id: Uuid,
    pub provider: String,
    pub provider_subject: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalSource {
    DiscordInteraction,
    GithubReview,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Approve,
    Reject,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalAttestation {
    pub id: Uuid,
    pub subject: ApprovalSubject,
    pub subject_sha256: String,
    pub approver: TrustedActorRef,
    pub source: ApprovalSource,
    pub source_interaction_id: String,
    pub decision: ApprovalDecision,
    pub decided_at: String,
}

impl ApprovalAttestation {
    #[must_use]
    pub fn matches_subject(&self, subject: &ApprovalSubject) -> bool {
        self.subject == *subject && self.subject_sha256 == subject.digest_hex()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn subject() -> ApprovalSubject {
        ApprovalSubject {
            contract_version: HUMAN_APPROVAL_CONTRACT_VERSION.into(),
            run_id: RunId::from_uuid(
                Uuid::parse_str("018f47d2-4c4b-7e95-8e55-8d00b3a55f61").unwrap(),
            ),
            node_id: "approve-production-change".into(),
            repository: Some("example/project".into()),
            pull_request_number: Some(42),
            expected_head_sha: Some("a".repeat(40)),
            action_sha256: "b".repeat(64),
            policy_version: "production-change/v1".into(),
        }
    }

    #[test]
    fn canonical_subject_digest_is_stable() {
        let first = subject();
        let round_trip: ApprovalSubject = serde_json::from_slice(&first.canonical_bytes()).unwrap();
        assert_eq!(first, round_trip);
        assert_eq!(first.digest(), round_trip.digest());
        assert_eq!(first.digest_hex().len(), 64);
    }

    #[test]
    fn every_security_binding_changes_the_digest() {
        let original = subject();

        let mut changed = original.clone();
        changed.expected_head_sha = Some("c".repeat(40));
        assert_ne!(original.digest(), changed.digest());

        let mut changed = original.clone();
        changed.action_sha256 = "d".repeat(64);
        assert_ne!(original.digest(), changed.digest());

        let mut changed = original.clone();
        changed.policy_version = "production-change/v2".into();
        assert_ne!(original.digest(), changed.digest());

        let mut changed = original.clone();
        changed.node_id = "another-gate".into();
        assert_ne!(original.digest(), changed.digest());
    }

    #[test]
    fn attestation_only_matches_the_exact_subject() {
        let subject = subject();
        let attestation = ApprovalAttestation {
            id: Uuid::nil(),
            subject: subject.clone(),
            subject_sha256: subject.digest_hex(),
            approver: TrustedActorRef {
                human_identity_id: Uuid::nil(),
                provider: "discord".into(),
                provider_subject: "123456789".into(),
            },
            source: ApprovalSource::DiscordInteraction,
            source_interaction_id: "987654321".into(),
            decision: ApprovalDecision::Approve,
            decided_at: "2026-12-22T23:00:00Z".into(),
        };
        assert!(attestation.matches_subject(&subject));

        let mut stale = subject;
        stale.expected_head_sha = Some("e".repeat(40));
        assert!(!attestation.matches_subject(&stale));
    }
}
