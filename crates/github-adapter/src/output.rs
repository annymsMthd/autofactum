mod exact_candidate;
pub use exact_candidate::*;

use std::{collections::HashMap, fmt, sync::Arc};

use autofactum_domain::RunId;
use autofactum_storage::{PgRunRepository, StoreError};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Method, StatusCode};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub struct GithubToken(String);

impl GithubToken {
    #[must_use]
    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for GithubToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("GithubToken([REDACTED])")
    }
}

#[allow(async_fn_in_trait)]
pub trait GithubCredentialProvider: Send + Sync {
    async fn resolve(&self, repository: &str) -> Result<GithubToken, GithubOutputError>;
}

/// Credential role accepted only for immutable workflow-source reads.
///
/// Target-publication credentials cannot be wired into the source slot:
/// ```compile_fail
/// use autofactum_github_adapter::{GithubWorkflowSourceCredential, StoredGithubCredentialProvider};
/// fn source<C: GithubWorkflowSourceCredential>() {}
/// source::<StoredGithubCredentialProvider>();
/// ```
pub trait GithubWorkflowSourceCredential: GithubCredentialProvider {}

/// Credential role accepted for target issue intake and publication writes.
///
/// Source credentials cannot be wired into a target write slot:
/// ```compile_fail
/// use autofactum_github_adapter::{GithubTargetPublicationCredential, StoredGithubWorkflowSourceCredentialProvider};
/// fn target<C: GithubTargetPublicationCredential>() {}
/// target::<StoredGithubWorkflowSourceCredentialProvider>();
/// ```
pub trait GithubTargetPublicationCredential: GithubCredentialProvider {}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileChange {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestPlan {
    pub repository: String,
    pub base_branch: String,
    pub head_branch: String,
    pub commit_message: String,
    pub title: String,
    pub body: String,
    pub files: Vec<FileChange>,
}

impl PullRequestPlan {
    pub fn normalized(mut self) -> Result<Self, GithubOutputError> {
        if self.repository.split('/').count() != 2
            || self.repository.contains("..")
            || self
                .repository
                .chars()
                .any(|character| !(character.is_ascii_alphanumeric() || ".-_/".contains(character)))
        {
            return Err(GithubOutputError::InvalidPlan("invalid repository".into()));
        }
        if self.files.is_empty() {
            return Err(GithubOutputError::InvalidPlan(
                "at least one file change is required".into(),
            ));
        }
        self.files.sort_by(|left, right| left.path.cmp(&right.path));
        if self
            .files
            .windows(2)
            .any(|files| files[0].path == files[1].path)
        {
            return Err(GithubOutputError::InvalidPlan(
                "file paths must be unique".into(),
            ));
        }
        Ok(self)
    }

    #[must_use]
    pub fn action_digest(&self) -> [u8; 32] {
        Sha256::digest(
            serde_json::to_vec(self).expect("pull request plan serialization is infallible"),
        )
        .into()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BranchReceipt {
    pub head_sha: String,
    pub request_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommitReceipt {
    pub commit_sha: String,
    pub request_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PushReceipt {
    pub request_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestReceipt {
    pub number: u64,
    pub url: String,
    pub request_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GithubPullRequestResult {
    pub repository: String,
    pub branch: String,
    pub commit_sha: String,
    pub pull_request_number: u64,
    pub pull_request_url: String,
    pub provider_request_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestApprovalPolicy {
    pub required_approvals: u32,
    pub require_status_checks: bool,
    pub allow_draft: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PullRequestApprovalObservation {
    pub current_head_sha: String,
    pub author_login: String,
    pub author_account_type: String,
    pub state: String,
    pub draft: bool,
    pub approvals: u32,
    pub changes_requested: bool,
    pub checks_passed: bool,
    pub satisfied: bool,
    pub reason: String,
}

#[allow(async_fn_in_trait)]
pub trait GithubWriteApi: Send + Sync {
    async fn ensure_branch(
        &self,
        token: &GithubToken,
        plan: &PullRequestPlan,
    ) -> Result<BranchReceipt, GithubOutputError>;

    async fn ensure_commit(
        &self,
        token: &GithubToken,
        plan: &PullRequestPlan,
        branch_head: &str,
        idempotency_key: &str,
    ) -> Result<CommitReceipt, GithubOutputError>;

    async fn push_branch(
        &self,
        token: &GithubToken,
        plan: &PullRequestPlan,
        commit_sha: &str,
    ) -> Result<PushReceipt, GithubOutputError>;

    async fn ensure_pull_request(
        &self,
        token: &GithubToken,
        plan: &PullRequestPlan,
    ) -> Result<PullRequestReceipt, GithubOutputError>;
}

#[allow(async_fn_in_trait)]
pub trait GithubPullRequestReviewApi: Send + Sync {
    async fn observe_pull_request_approval(
        &self,
        token: &GithubToken,
        repository: &str,
        pull_request_number: u64,
        expected_head_sha: &str,
        policy: &PullRequestApprovalPolicy,
    ) -> Result<PullRequestApprovalObservation, GithubOutputError>;
}

#[derive(Clone)]
pub struct GovernedGithubOutput<A, C> {
    api: Arc<A>,
    credentials: Arc<C>,
    repository: PgRunRepository,
}

impl<A: GithubWriteApi, C: GithubTargetPublicationCredential> GovernedGithubOutput<A, C> {
    #[must_use]
    pub fn new(api: Arc<A>, credentials: Arc<C>, repository: PgRunRepository) -> Self {
        Self {
            api,
            credentials,
            repository,
        }
    }

    pub async fn plan(
        &self,
        run_id: RunId,
        node_id: &str,
        plan: PullRequestPlan,
    ) -> Result<[u8; 32], GithubOutputError> {
        let plan = plan.normalized()?;
        let digest = plan.action_digest();
        self.repository
            .plan_provider_operation(
                run_id,
                node_id,
                "github",
                &idempotency_key(run_id, node_id),
                &digest,
                &serde_json::to_value(&plan)?,
            )
            .await?;
        Ok(digest)
    }

    pub async fn observe_pull_request_approval(
        &self,
        repository: &str,
        pull_request_number: u64,
        expected_head_sha: &str,
        policy: &PullRequestApprovalPolicy,
    ) -> Result<PullRequestApprovalObservation, GithubOutputError>
    where
        A: GithubPullRequestReviewApi,
    {
        let token = self.credentials.resolve(repository).await?;
        self.api
            .observe_pull_request_approval(
                &token,
                repository,
                pull_request_number,
                expected_head_sha,
                policy,
            )
            .await
    }

    pub async fn execute(
        &self,
        run_id: RunId,
        node_id: &str,
        plan: PullRequestPlan,
        approved_digest: &[u8; 32],
    ) -> Result<GithubPullRequestResult, GithubOutputError> {
        let plan = plan.normalized()?;
        let digest = plan.action_digest();
        if &digest != approved_digest {
            return Err(GithubOutputError::ApprovalDigestMismatch);
        }

        let key = idempotency_key(run_id, node_id);
        let operation = self
            .repository
            .plan_provider_operation(
                run_id,
                node_id,
                "github",
                &key,
                &digest,
                &serde_json::to_value(&plan)?,
            )
            .await?;
        if let Some(response) = operation.response {
            return Ok(serde_json::from_value(response)?);
        }

        let token = self.credentials.resolve(&plan.repository).await?;
        let branch = self.api.ensure_branch(&token, &plan).await?;
        let commit = self
            .api
            .ensure_commit(&token, &plan, &branch.head_sha, &key)
            .await?;
        let push = self
            .api
            .push_branch(&token, &plan, &commit.commit_sha)
            .await?;
        let pull_request = self.api.ensure_pull_request(&token, &plan).await?;

        let mut request_ids = Vec::new();
        request_ids.extend(branch.request_ids);
        request_ids.extend(commit.request_ids);
        request_ids.extend(push.request_ids);
        request_ids.extend(pull_request.request_ids);

        let result = GithubPullRequestResult {
            repository: plan.repository,
            branch: plan.head_branch,
            commit_sha: commit.commit_sha,
            pull_request_number: pull_request.number,
            pull_request_url: pull_request.url,
            provider_request_ids: request_ids,
        };
        self.repository
            .complete_provider_operation("github", &key, &digest, &serde_json::to_value(&result)?)
            .await?;
        Ok(result)
    }
}

#[derive(Clone)]
pub struct HttpGithubWriteApi {
    client: reqwest::Client,
    base_url: String,
}

impl HttpGithubWriteApi {
    pub fn new() -> Result<Self, GithubOutputError> {
        Ok(Self {
            client: reqwest::Client::builder()
                .user_agent("autofactum/0.1")
                .build()?,
            base_url: "https://api.github.com".into(),
        })
    }

    pub fn with_base_url(base_url: String) -> Result<Self, GithubOutputError> {
        let mut api = Self::new()?;
        api.base_url = base_url;
        Ok(api)
    }

    fn request(&self, token: &GithubToken, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.client
            .request(method, format!("{}{}", self.base_url, path))
            .bearer_auth(token.expose())
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
    }

    async fn json<T: DeserializeOwned>(
        &self,
        response: reqwest::Response,
    ) -> Result<(T, Vec<String>), GithubOutputError> {
        let request_ids = request_ids(&response);
        let status = response.status();
        if !status.is_success() {
            return Err(GithubOutputError::Github {
                status,
                body: response.text().await.unwrap_or_default(),
            });
        }
        Ok((response.json().await?, request_ids))
    }
}

impl GithubWriteApi for HttpGithubWriteApi {
    async fn ensure_branch(
        &self,
        token: &GithubToken,
        plan: &PullRequestPlan,
    ) -> Result<BranchReceipt, GithubOutputError> {
        let branch_path = format!(
            "/repos/{}/git/ref/heads/{}",
            plan.repository, plan.head_branch
        );
        let existing = self
            .request(token, Method::GET, &branch_path)
            .send()
            .await?;
        if existing.status().is_success() {
            let (reference, request_ids): (GitReference, _) = self.json(existing).await?;
            return Ok(BranchReceipt {
                head_sha: reference.object.sha,
                request_ids,
            });
        }
        if existing.status() != StatusCode::NOT_FOUND {
            self.json::<Value>(existing).await?;
            unreachable!();
        }

        let base = self
            .request(
                token,
                Method::GET,
                &format!(
                    "/repos/{}/git/ref/heads/{}",
                    plan.repository, plan.base_branch
                ),
            )
            .send()
            .await?;
        let (base, mut request_ids): (GitReference, _) = self.json(base).await?;
        let created = self
            .request(
                token,
                Method::POST,
                &format!("/repos/{}/git/refs", plan.repository),
            )
            .json(&json!({
                "ref": format!("refs/heads/{}", plan.head_branch),
                "sha": base.object.sha,
            }))
            .send()
            .await?;
        let (created, created_ids): (GitReference, _) = self.json(created).await?;
        request_ids.extend(created_ids);
        Ok(BranchReceipt {
            head_sha: created.object.sha,
            request_ids,
        })
    }

    async fn ensure_commit(
        &self,
        token: &GithubToken,
        plan: &PullRequestPlan,
        branch_head: &str,
        idempotency_key: &str,
    ) -> Result<CommitReceipt, GithubOutputError> {
        let current = self
            .request(
                token,
                Method::GET,
                &format!("/repos/{}/git/commits/{branch_head}", plan.repository),
            )
            .send()
            .await?;
        let (current, mut request_ids): (GitCommit, _) = self.json(current).await?;
        let marker = format!("[autofactum:{idempotency_key}]");
        if current.message.contains(&marker) {
            return Ok(CommitReceipt {
                commit_sha: branch_head.to_owned(),
                request_ids,
            });
        }

        let mut tree_entries = Vec::new();
        for file in &plan.files {
            let blob = self
                .request(
                    token,
                    Method::POST,
                    &format!("/repos/{}/git/blobs", plan.repository),
                )
                .json(&json!({
                    "content": STANDARD.encode(file.content.as_bytes()),
                    "encoding": "base64",
                }))
                .send()
                .await?;
            let (blob, blob_ids): (ShaResponse, _) = self.json(blob).await?;
            request_ids.extend(blob_ids);
            tree_entries.push(json!({
                "path": file.path,
                "mode": "100644",
                "type": "blob",
                "sha": blob.sha,
            }));
        }

        let tree = self
            .request(
                token,
                Method::POST,
                &format!("/repos/{}/git/trees", plan.repository),
            )
            .json(&json!({"base_tree": current.tree.sha, "tree": tree_entries}))
            .send()
            .await?;
        let (tree, tree_ids): (ShaResponse, _) = self.json(tree).await?;
        request_ids.extend(tree_ids);

        let commit = self
            .request(
                token,
                Method::POST,
                &format!("/repos/{}/git/commits", plan.repository),
            )
            .json(&json!({
                "message": format!("{}\n\n{}", plan.commit_message, marker),
                "tree": tree.sha,
                "parents": [branch_head],
            }))
            .send()
            .await?;
        let (commit, commit_ids): (ShaResponse, _) = self.json(commit).await?;
        request_ids.extend(commit_ids);

        Ok(CommitReceipt {
            commit_sha: commit.sha,
            request_ids,
        })
    }

    async fn push_branch(
        &self,
        token: &GithubToken,
        plan: &PullRequestPlan,
        commit_sha: &str,
    ) -> Result<PushReceipt, GithubOutputError> {
        let response = self
            .request(
                token,
                Method::PATCH,
                &format!(
                    "/repos/{}/git/refs/heads/{}",
                    plan.repository, plan.head_branch
                ),
            )
            .json(&json!({"sha": commit_sha, "force": false}))
            .send()
            .await?;
        let (_, request_ids): (Value, _) = self.json(response).await?;
        Ok(PushReceipt { request_ids })
    }

    async fn ensure_pull_request(
        &self,
        token: &GithubToken,
        plan: &PullRequestPlan,
    ) -> Result<PullRequestReceipt, GithubOutputError> {
        let owner = plan
            .repository
            .split('/')
            .next()
            .expect("validated repository");
        let existing = self
            .request(
                token,
                Method::GET,
                &format!("/repos/{}/pulls", plan.repository),
            )
            .query(&[
                ("state", "open"),
                ("head", &format!("{owner}:{}", plan.head_branch)),
                ("base", &plan.base_branch),
            ])
            .send()
            .await?;
        let (existing, mut request_ids): (Vec<PullRequestResponse>, _) =
            self.json(existing).await?;
        if let Some(existing) = existing.into_iter().next() {
            return Ok(PullRequestReceipt {
                number: existing.number,
                url: existing.html_url,
                request_ids,
            });
        }

        let created = self
            .request(
                token,
                Method::POST,
                &format!("/repos/{}/pulls", plan.repository),
            )
            .json(&json!({
                "title": plan.title,
                "body": plan.body,
                "head": plan.head_branch,
                "base": plan.base_branch,
            }))
            .send()
            .await?;
        let (created, created_ids): (PullRequestResponse, _) = self.json(created).await?;
        request_ids.extend(created_ids);
        Ok(PullRequestReceipt {
            number: created.number,
            url: created.html_url,
            request_ids,
        })
    }
}

impl GithubPullRequestReviewApi for HttpGithubWriteApi {
    async fn observe_pull_request_approval(
        &self,
        token: &GithubToken,
        repository: &str,
        pull_request_number: u64,
        expected_head_sha: &str,
        policy: &PullRequestApprovalPolicy,
    ) -> Result<PullRequestApprovalObservation, GithubOutputError> {
        let pull = self
            .request(
                token,
                Method::GET,
                &format!("/repos/{repository}/pulls/{pull_request_number}"),
            )
            .send()
            .await?;
        let (pull, _): (PullRequestStateResponse, _) = self.json(pull).await?;

        let reviews = self
            .request(
                token,
                Method::GET,
                &format!("/repos/{repository}/pulls/{pull_request_number}/reviews"),
            )
            .query(&[("per_page", "100")])
            .send()
            .await?;
        let (reviews, _): (Vec<PullRequestReviewResponse>, _) = self.json(reviews).await?;
        let checks_passed = if policy.require_status_checks {
            let checks = self
                .request(
                    token,
                    Method::GET,
                    &format!("/repos/{repository}/commits/{expected_head_sha}/check-runs"),
                )
                .query(&[("per_page", "100")])
                .send()
                .await?;
            let (checks, _): (CheckRunsResponse, _) = self.json(checks).await?;
            !checks.check_runs.is_empty()
                && checks.check_runs.iter().all(|check| {
                    check.status == "completed"
                        && matches!(
                            check.conclusion.as_deref(),
                            Some("success" | "neutral" | "skipped")
                        )
                })
        } else {
            true
        };

        Ok(evaluate_pull_request_approval(
            pull,
            reviews,
            expected_head_sha,
            policy,
            checks_passed,
        ))
    }
}

fn evaluate_pull_request_approval(
    pull: PullRequestStateResponse,
    reviews: Vec<PullRequestReviewResponse>,
    expected_head_sha: &str,
    policy: &PullRequestApprovalPolicy,
    checks_passed: bool,
) -> PullRequestApprovalObservation {
    let mut latest = HashMap::<String, PullRequestReviewResponse>::new();
    for review in reviews {
        let replace = latest
            .get(&review.user.login)
            .is_none_or(|existing| review.id > existing.id);
        if replace {
            latest.insert(review.user.login.clone(), review);
        }
    }
    let approvals = latest
        .values()
        .filter(|review| {
            review.state == "APPROVED" && review.commit_id.as_deref() == Some(expected_head_sha)
        })
        .count() as u32;
    let changes_requested = latest.values().any(|review| {
        review.state == "CHANGES_REQUESTED"
            && review.commit_id.as_deref() == Some(expected_head_sha)
    });

    let reason = if pull.head.sha != expected_head_sha {
        "head_changed"
    } else if pull.state != "open" {
        "pull_request_not_open"
    } else if pull.draft && !policy.allow_draft {
        "draft_not_allowed"
    } else if changes_requested {
        "changes_requested"
    } else if approvals < policy.required_approvals {
        "insufficient_approvals"
    } else if !checks_passed {
        "status_checks_not_passing"
    } else {
        "approved"
    };
    PullRequestApprovalObservation {
        current_head_sha: pull.head.sha,
        author_login: pull.user.login,
        author_account_type: pull.user.account_type,
        state: pull.state,
        draft: pull.draft,
        approvals,
        changes_requested,
        checks_passed,
        satisfied: reason == "approved",
        reason: reason.into(),
    }
}

#[derive(Debug, Deserialize)]
struct PullRequestStateResponse {
    state: String,
    draft: bool,
    head: PullRequestHeadResponse,
    user: GithubUserResponse,
}

#[derive(Debug, Deserialize)]
struct PullRequestHeadResponse {
    sha: String,
}

#[derive(Debug, Deserialize)]
struct PullRequestReviewResponse {
    id: u64,
    state: String,
    commit_id: Option<String>,
    user: GithubUserResponse,
}

#[derive(Debug, Deserialize)]
struct GithubUserResponse {
    login: String,
    #[serde(rename = "type")]
    account_type: String,
}

#[derive(Debug, Deserialize)]
struct CheckRunsResponse {
    check_runs: Vec<CheckRunResponse>,
}

#[derive(Debug, Deserialize)]
struct CheckRunResponse {
    status: String,
    conclusion: Option<String>,
}

#[derive(Debug, Deserialize)]
struct GitReference {
    object: ShaResponse,
}

#[derive(Debug, Deserialize)]
struct GitCommit {
    message: String,
    tree: ShaResponse,
}

#[derive(Debug, Deserialize)]
struct ShaResponse {
    sha: String,
}

#[derive(Debug, Deserialize)]
struct PullRequestResponse {
    number: u64,
    html_url: String,
}

#[derive(Debug, Error)]
pub enum GithubOutputError {
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error("GitHub returned {status}: {body}")]
    Github { status: StatusCode, body: String },
    #[error(transparent)]
    Storage(#[from] StoreError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error("pull request plan is invalid: {0}")]
    InvalidPlan(String),
    #[error("approved action digest does not match the pull request plan")]
    ApprovalDigestMismatch,
    #[error("GitHub credential resolution failed")]
    CredentialResolution,
}

fn idempotency_key(run_id: RunId, node_id: &str) -> String {
    format!("{}:{node_id}", run_id.into_uuid())
}

fn request_ids(response: &reqwest::Response) -> Vec<String> {
    response
        .headers()
        .get("x-github-request-id")
        .and_then(|value| value.to_str().ok())
        .map(|value| vec![value.to_owned()])
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use autofactum_domain::{BlueprintVersionId, RunId};
    use autofactum_storage::{NewBlueprintVersion, NewRun, PgRunRepository};
    use serde_json::json;
    use sqlx::PgPool;

    use super::{
        BranchReceipt, CommitReceipt, FileChange, GithubCredentialProvider, GithubOutputError,
        GithubPullRequestResult, GithubToken, GithubUserResponse, GithubWriteApi,
        GovernedGithubOutput, PullRequestApprovalPolicy, PullRequestHeadResponse, PullRequestPlan,
        PullRequestReceipt, PullRequestReviewResponse, PullRequestStateResponse, PushReceipt,
        evaluate_pull_request_approval,
    };

    fn pull(head: &str, state: &str, draft: bool) -> PullRequestStateResponse {
        PullRequestStateResponse {
            state: state.into(),
            draft,
            head: PullRequestHeadResponse { sha: head.into() },
            user: GithubUserResponse {
                login: "author".into(),
                account_type: "User".into(),
            },
        }
    }

    fn review(id: u64, state: &str, commit_id: &str) -> PullRequestReviewResponse {
        PullRequestReviewResponse {
            id,
            state: state.into(),
            commit_id: Some(commit_id.into()),
            user: GithubUserResponse {
                login: "reviewer".into(),
                account_type: "User".into(),
            },
        }
    }

    #[test]
    fn pull_request_gate_binds_policy_to_current_head_and_review_state() {
        let expected = "a".repeat(40);
        let policy = PullRequestApprovalPolicy {
            required_approvals: 1,
            require_status_checks: true,
            allow_draft: false,
        };

        let approved = evaluate_pull_request_approval(
            pull(&expected, "open", false),
            vec![review(1, "APPROVED", &expected)],
            &expected,
            &policy,
            true,
        );
        assert!(approved.satisfied);
        assert_eq!(approved.reason, "approved");

        let stale = evaluate_pull_request_approval(
            pull(&"b".repeat(40), "open", false),
            vec![review(1, "APPROVED", &expected)],
            &expected,
            &policy,
            true,
        );
        assert!(!stale.satisfied);
        assert_eq!(stale.reason, "head_changed");

        let old_review = evaluate_pull_request_approval(
            pull(&expected, "open", false),
            vec![review(1, "APPROVED", &"b".repeat(40))],
            &expected,
            &policy,
            true,
        );
        assert!(!old_review.satisfied);
        assert_eq!(old_review.reason, "insufficient_approvals");

        let draft = evaluate_pull_request_approval(
            pull(&expected, "open", true),
            vec![review(1, "APPROVED", &expected)],
            &expected,
            &policy,
            true,
        );
        assert_eq!(draft.reason, "draft_not_allowed");

        let changes_requested = evaluate_pull_request_approval(
            pull(&expected, "open", false),
            vec![
                review(1, "APPROVED", &expected),
                review(2, "CHANGES_REQUESTED", &expected),
            ],
            &expected,
            &policy,
            true,
        );
        assert_eq!(changes_requested.reason, "changes_requested");

        let checks = evaluate_pull_request_approval(
            pull(&expected, "open", false),
            vec![review(1, "APPROVED", &expected)],
            &expected,
            &policy,
            false,
        );
        assert_eq!(checks.reason, "status_checks_not_passing");

        let closed = evaluate_pull_request_approval(
            pull(&expected, "closed", false),
            vec![review(1, "APPROVED", &expected)],
            &expected,
            &policy,
            true,
        );
        assert_eq!(closed.reason, "pull_request_not_open");
    }

    #[derive(Default)]
    struct FakeCredentials {
        resolutions: AtomicUsize,
    }

    impl super::GithubTargetPublicationCredential for FakeCredentials {}

    impl GithubCredentialProvider for FakeCredentials {
        async fn resolve(&self, _repository: &str) -> Result<GithubToken, GithubOutputError> {
            self.resolutions.fetch_add(1, Ordering::SeqCst);
            Ok(GithubToken::new("secret-token-never-audited".into()))
        }
    }

    #[derive(Default)]
    struct FakeWriteApi {
        calls: Mutex<Vec<&'static str>>,
    }

    impl GithubWriteApi for FakeWriteApi {
        async fn ensure_branch(
            &self,
            _token: &GithubToken,
            _plan: &PullRequestPlan,
        ) -> Result<BranchReceipt, GithubOutputError> {
            self.calls.lock().unwrap().push("branch");
            Ok(BranchReceipt {
                head_sha: "base-sha".into(),
                request_ids: vec!["REQ-BRANCH".into()],
            })
        }

        async fn ensure_commit(
            &self,
            _token: &GithubToken,
            _plan: &PullRequestPlan,
            _branch_head: &str,
            _idempotency_key: &str,
        ) -> Result<CommitReceipt, GithubOutputError> {
            self.calls.lock().unwrap().push("commit");
            Ok(CommitReceipt {
                commit_sha: "commit-sha".into(),
                request_ids: vec!["REQ-COMMIT".into()],
            })
        }

        async fn push_branch(
            &self,
            _token: &GithubToken,
            _plan: &PullRequestPlan,
            _commit_sha: &str,
        ) -> Result<PushReceipt, GithubOutputError> {
            self.calls.lock().unwrap().push("push");
            Ok(PushReceipt {
                request_ids: vec!["REQ-PUSH".into()],
            })
        }

        async fn ensure_pull_request(
            &self,
            _token: &GithubToken,
            _plan: &PullRequestPlan,
        ) -> Result<PullRequestReceipt, GithubOutputError> {
            self.calls.lock().unwrap().push("pull_request");
            Ok(PullRequestReceipt {
                number: 17,
                url: "https://github.com/example/autofactum/pull/17".into(),
                request_ids: vec!["REQ-PR".into()],
            })
        }
    }

    fn plan() -> PullRequestPlan {
        PullRequestPlan {
            repository: "example/autofactum".into(),
            base_branch: "main".into(),
            head_branch: "autofactum/feature-42".into(),
            commit_message: "feat: implement issue 42".into(),
            title: "feat: implement issue 42".into(),
            body: "Generated through the governed adapter.".into(),
            files: vec![FileChange {
                path: "feature.txt".into(),
                content: "governed change".into(),
            }],
        }
    }

    async fn create_run(pool: &PgPool) -> (PgRunRepository, RunId) {
        let repository = PgRunRepository::new(pool.clone());
        let blueprint_id = BlueprintVersionId::new();
        let run_id = RunId::new();
        repository
            .insert_blueprint_version(&NewBlueprintVersion {
                id: blueprint_id,
                name: "github-output-test".into(),
                version: "abcdef2".into(),
                definition: json!({}),
                content_sha256: [12; 32],
            })
            .await
            .unwrap();
        repository
            .create_run(&NewRun {
                id: run_id,
                blueprint_version_id: blueprint_id,
                input: json!({}),
                input_sha256: [13; 32],
            })
            .await
            .unwrap();
        (repository, run_id)
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn exact_approval_executes_once_and_audits_no_secret(pool: PgPool) {
        let (repository, run_id) = create_run(&pool).await;
        let api = Arc::new(FakeWriteApi::default());
        let credentials = Arc::new(FakeCredentials::default());
        let output =
            GovernedGithubOutput::new(api.clone(), credentials.clone(), repository.clone());
        let plan = plan();

        let digest = output
            .plan(run_id, "propose-pr", plan.clone())
            .await
            .unwrap();
        assert_eq!(credentials.resolutions.load(Ordering::SeqCst), 0);

        let mut wrong_digest = digest;
        wrong_digest[0] ^= 0xff;
        assert!(matches!(
            output
                .execute(run_id, "propose-pr", plan.clone(), &wrong_digest)
                .await,
            Err(GithubOutputError::ApprovalDigestMismatch)
        ));
        assert_eq!(credentials.resolutions.load(Ordering::SeqCst), 0);
        assert!(api.calls.lock().unwrap().is_empty());

        let expected = GithubPullRequestResult {
            repository: "example/autofactum".into(),
            branch: "autofactum/feature-42".into(),
            commit_sha: "commit-sha".into(),
            pull_request_number: 17,
            pull_request_url: "https://github.com/example/autofactum/pull/17".into(),
            provider_request_ids: vec![
                "REQ-BRANCH".into(),
                "REQ-COMMIT".into(),
                "REQ-PUSH".into(),
                "REQ-PR".into(),
            ],
        };
        assert_eq!(
            output
                .execute(run_id, "propose-pr", plan.clone(), &digest)
                .await
                .unwrap(),
            expected
        );
        assert_eq!(
            output
                .execute(run_id, "propose-pr", plan.clone(), &digest)
                .await
                .unwrap(),
            expected
        );

        assert_eq!(credentials.resolutions.load(Ordering::SeqCst), 1);
        assert_eq!(
            *api.calls.lock().unwrap(),
            ["branch", "commit", "push", "pull_request"]
        );

        let operation = repository
            .plan_provider_operation(
                run_id,
                "propose-pr",
                "github",
                &format!("{}:propose-pr", run_id.into_uuid()),
                &digest,
                &serde_json::to_value(plan).unwrap(),
            )
            .await
            .unwrap();
        let audit = format!("{operation:?}");
        assert!(!audit.contains("secret-token-never-audited"));
        assert!(audit.contains("REQ-PR"));
    }
}
