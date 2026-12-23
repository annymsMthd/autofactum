use std::collections::{BTreeMap, BTreeSet};

use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use thiserror::Error;

use crate::GithubToken;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GithubMergePolicy {
    pub required_checks: BTreeSet<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GithubMergeObservation {
    pub current_head_sha: String,
    pub author_login: String,
    pub state: String,
    pub draft: bool,
    pub merged: bool,
    pub merge_commit_sha: Option<String>,
    pub checks: BTreeMap<String, String>,
    pub eligible: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GithubMergeReceipt {
    pub provider_request_id: Option<String>,
    pub merge_commit_sha: String,
}

#[allow(async_fn_in_trait)]
pub trait GithubMergeApi: Send + Sync {
    async fn observe_merge_candidate(
        &self,
        token: &GithubToken,
        repository: &str,
        pull_request_number: u64,
        expected_head_sha: &str,
        policy: &GithubMergePolicy,
    ) -> Result<GithubMergeObservation, GithubMergeError>;

    async fn merge_exact_head(
        &self,
        token: &GithubToken,
        repository: &str,
        pull_request_number: u64,
        expected_head_sha: &str,
    ) -> Result<GithubMergeReceipt, GithubMergeError>;
}

#[derive(Clone)]
pub struct HttpGithubMergeApi {
    client: reqwest::Client,
    base_url: String,
}

impl HttpGithubMergeApi {
    pub fn new() -> Result<Self, GithubMergeError> {
        Ok(Self {
            client: reqwest::Client::builder()
                .user_agent("autofactum/0.1")
                .build()?,
            base_url: "https://api.github.com".into(),
        })
    }

    pub fn with_base_url(base_url: String) -> Result<Self, GithubMergeError> {
        let mut api = Self::new()?;
        api.base_url = base_url.trim_end_matches('/').into();
        Ok(api)
    }

    fn request(&self, token: &GithubToken, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{}", self.base_url, path))
            .bearer_auth(token.expose())
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
    }

    async fn response_json<T: DeserializeOwned>(
        response: reqwest::Response,
    ) -> Result<(T, Option<String>), GithubMergeError> {
        let request_id = response
            .headers()
            .get("x-github-request-id")
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let status = response.status();
        if !status.is_success() {
            return Err(GithubMergeError::ProviderRejected(status.as_u16()));
        }
        let value = response
            .json()
            .await
            .map_err(|_| GithubMergeError::InvalidResponse)?;
        Ok((value, request_id))
    }
}

impl GithubMergeApi for HttpGithubMergeApi {
    async fn observe_merge_candidate(
        &self,
        token: &GithubToken,
        repository: &str,
        pull_request_number: u64,
        expected_head_sha: &str,
        policy: &GithubMergePolicy,
    ) -> Result<GithubMergeObservation, GithubMergeError> {
        validate_binding(repository, pull_request_number, expected_head_sha)?;
        let pull = self
            .request(
                token,
                Method::GET,
                &format!("/repos/{repository}/pulls/{pull_request_number}"),
            )
            .send()
            .await?;
        let (pull, _): (PullResponse, _) = Self::response_json(pull).await?;

        let mut checks = BTreeMap::new();
        if !policy.required_checks.is_empty() {
            let response = self
                .request(
                    token,
                    Method::GET,
                    &format!("/repos/{repository}/commits/{expected_head_sha}/check-runs"),
                )
                .query(&[("per_page", "100")])
                .send()
                .await?;
            let (response, _): (CheckRunsResponse, _) = Self::response_json(response).await?;
            for check in response.check_runs {
                let state = if check.status == "completed" {
                    check.conclusion.unwrap_or_else(|| "pending".into())
                } else {
                    "pending".into()
                };
                checks.insert(check.name, state);
            }
        }

        Ok(evaluate_observation(
            pull,
            expected_head_sha,
            policy,
            checks,
        ))
    }

    async fn merge_exact_head(
        &self,
        token: &GithubToken,
        repository: &str,
        pull_request_number: u64,
        expected_head_sha: &str,
    ) -> Result<GithubMergeReceipt, GithubMergeError> {
        validate_binding(repository, pull_request_number, expected_head_sha)?;
        let response = self
            .request(
                token,
                Method::PUT,
                &format!("/repos/{repository}/pulls/{pull_request_number}/merge"),
            )
            .json(&json!({"sha": expected_head_sha}))
            .send()
            .await?;
        let (receipt, request_id): (MergeResponse, _) = Self::response_json(response).await?;
        if !receipt.merged || !valid_sha(&receipt.sha) {
            return Err(GithubMergeError::ProviderRejected(
                StatusCode::CONFLICT.as_u16(),
            ));
        }
        Ok(GithubMergeReceipt {
            provider_request_id: request_id,
            merge_commit_sha: receipt.sha,
        })
    }
}

fn evaluate_observation(
    pull: PullResponse,
    expected_head_sha: &str,
    policy: &GithubMergePolicy,
    checks: BTreeMap<String, String>,
) -> GithubMergeObservation {
    let checks_satisfied = policy
        .required_checks
        .iter()
        .all(|required| checks.get(required).is_some_and(|state| state == "success"));
    let reason = if pull.head.sha != expected_head_sha {
        "head_changed"
    } else if pull.merged {
        "already_merged"
    } else if pull.state != "open" {
        "pull_request_not_open"
    } else if pull.draft {
        "draft_not_allowed"
    } else if !checks_satisfied {
        "required_check_not_successful"
    } else {
        "eligible"
    };
    GithubMergeObservation {
        current_head_sha: pull.head.sha,
        author_login: pull.user.login,
        state: pull.state,
        draft: pull.draft,
        merged: pull.merged,
        merge_commit_sha: pull.merge_commit_sha,
        checks,
        eligible: reason == "eligible",
        reason: reason.into(),
    }
}

fn validate_binding(
    repository: &str,
    pull_request_number: u64,
    expected_head_sha: &str,
) -> Result<(), GithubMergeError> {
    let parts = repository.split('/').collect::<Vec<_>>();
    if parts.len() != 2
        || parts.iter().any(|part| part.is_empty())
        || !repository
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_/".contains(&byte))
        || pull_request_number == 0
        || !valid_sha(expected_head_sha)
    {
        return Err(GithubMergeError::InvalidBinding);
    }
    Ok(())
}

fn valid_sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Debug, Deserialize)]
struct PullResponse {
    state: String,
    draft: bool,
    #[serde(default)]
    merged: bool,
    merge_commit_sha: Option<String>,
    head: PullHead,
    user: PullUser,
}

#[derive(Debug, Deserialize)]
struct PullHead {
    sha: String,
}

#[derive(Debug, Deserialize)]
struct PullUser {
    login: String,
}

#[derive(Debug, Deserialize)]
struct CheckRunsResponse {
    check_runs: Vec<CheckRun>,
}

#[derive(Debug, Deserialize)]
struct CheckRun {
    name: String,
    status: String,
    conclusion: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MergeResponse {
    sha: String,
    merged: bool,
}

#[derive(Debug, Error)]
pub enum GithubMergeError {
    #[error("GitHub merge transport failed")]
    Transport(#[from] reqwest::Error),
    #[error("GitHub rejected the governed merge with status {0}")]
    ProviderRejected(u16),
    #[error("GitHub returned an invalid merge response")]
    InvalidResponse,
    #[error("GitHub merge binding is invalid")]
    InvalidBinding,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pull(head: &str, state: &str, draft: bool, merged: bool) -> PullResponse {
        PullResponse {
            state: state.into(),
            draft,
            merged,
            merge_commit_sha: merged.then(|| "b".repeat(40)),
            head: PullHead { sha: head.into() },
            user: PullUser {
                login: "author".into(),
            },
        }
    }

    fn policy() -> GithubMergePolicy {
        GithubMergePolicy {
            required_checks: BTreeSet::from(["build".into(), "postgres-tests".into()]),
        }
    }

    fn passing_checks() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("build".into(), "success".into()),
            ("postgres-tests".into(), "success".into()),
        ])
    }

    #[test]
    fn exact_open_head_with_all_required_checks_is_eligible() {
        let expected = "a".repeat(40);
        let observed = evaluate_observation(
            pull(&expected, "open", false, false),
            &expected,
            &policy(),
            passing_checks(),
        );
        assert!(observed.eligible);
        assert_eq!(observed.reason, "eligible");
    }

    #[test]
    fn mutable_pull_request_state_fails_closed() {
        let expected = "a".repeat(40);
        let stale = evaluate_observation(
            pull(&"c".repeat(40), "open", false, false),
            &expected,
            &policy(),
            passing_checks(),
        );
        assert_eq!(stale.reason, "head_changed");

        let draft = evaluate_observation(
            pull(&expected, "open", true, false),
            &expected,
            &policy(),
            passing_checks(),
        );
        assert_eq!(draft.reason, "draft_not_allowed");

        let closed = evaluate_observation(
            pull(&expected, "closed", false, false),
            &expected,
            &policy(),
            passing_checks(),
        );
        assert_eq!(closed.reason, "pull_request_not_open");

        let mut pending = passing_checks();
        pending.insert("build".into(), "pending".into());
        let checks = evaluate_observation(
            pull(&expected, "open", false, false),
            &expected,
            &policy(),
            pending,
        );
        assert_eq!(checks.reason, "required_check_not_successful");
    }

    #[test]
    fn already_merged_state_is_reconcilable_but_not_merge_eligible() {
        let expected = "a".repeat(40);
        let observed = evaluate_observation(
            pull(&expected, "closed", false, true),
            &expected,
            &policy(),
            passing_checks(),
        );
        assert!(!observed.eligible);
        assert!(observed.merged);
        assert_eq!(observed.reason, "already_merged");
        assert_eq!(observed.merge_commit_sha, Some("b".repeat(40)));
    }
}
