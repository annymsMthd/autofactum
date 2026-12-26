//! Exact GitHub candidate publication; not part of the legacy output executor.

use super::*;
use std::{collections::BTreeMap, time::Duration};

/// Input must come from an independently verified candidate and trusted action.
#[derive(Clone, Copy)]
pub struct ExactCandidatePr<'a> {
    pub plan: &'a PullRequestPlan,
    pub parent: &'a str,
    pub tree: &'a str,
    pub modes: &'a BTreeMap<String, String>,
    pub action_digest: [u8; 32],
}

#[derive(Debug, PartialEq, Eq)]
pub enum ExactPrState {
    Absent { base_sha: String },
    Conflict,
    Present(GithubPullRequestResult),
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ExactPrError {
    #[error("invalid exact GitHub action")]
    InvalidAction,
    #[error("exact GitHub action conflicts with remote state")]
    Drift,
    #[error("local authorization for the exact GitHub write was denied")]
    AuthorizationDenied,
    #[error("exact GitHub action could not be verified")]
    Unresolved,
}

/// Does not grant approval or persist an intent. Only a governed caller may
/// submit, once, after recording its durable intent. Observe never writes.
pub struct ExactGithubPublisher<C> {
    api: HttpGithubWriteApi,
    credentials: Arc<C>,
}

impl<C: GithubTargetPublicationCredential> ExactGithubPublisher<C> {
    pub fn new(credentials: Arc<C>) -> Result<Self, ExactPrError> {
        Self::at(credentials, "https://api.github.com".into())
    }

    /// Isolated adapter fixture; deliberately unavailable for non-loopback hosts.
    #[doc(hidden)]
    pub fn for_loopback_fixture(credentials: Arc<C>, base_url: &str) -> Result<Self, ExactPrError> {
        let url = reqwest::Url::parse(base_url).map_err(|_| ExactPrError::InvalidAction)?;
        if url.scheme() != "http"
            || !url
                .host_str()
                .and_then(|host| host.parse::<std::net::Ipv4Addr>().ok())
                .is_some_and(|ip| ip.is_loopback())
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(ExactPrError::InvalidAction);
        }
        Self::at(credentials, url.as_str().trim_end_matches('/').into())
    }

    fn at(credentials: Arc<C>, base_url: String) -> Result<Self, ExactPrError> {
        let client = reqwest::Client::builder()
            .user_agent("autofactum/0.1")
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| ExactPrError::Unresolved)?;
        Ok(Self {
            api: HttpGithubWriteApi { client, base_url },
            credentials,
        })
    }

    /// Read only the current PR from the repository-scoped GitHub API, never
    /// from a recorded URL, cached workflow output, or a caller-supplied host.
    pub async fn matches_live_review_head(
        &self,
        repository: &str,
        number: u64,
        expected_branch: &str,
        expected_head: &str,
    ) -> Result<bool, ExactPrError> {
        let valid_segment = |part: &str| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        if !repository
            .split_once('/')
            .is_some_and(|(owner, name)| valid_segment(owner) && valid_segment(name))
            || number == 0
            || !oid(expected_head)
        {
            return Err(ExactPrError::InvalidAction);
        }
        let token = self
            .credentials
            .resolve(repository)
            .await
            .map_err(|_| ExactPrError::Unresolved)?;
        let mut response = send(
            self.api
                .request(
                    &token,
                    Method::GET,
                    &format!("/repos/{repository}/pulls/{number}"),
                )
                .header(reqwest::header::CACHE_CONTROL, "no-cache, no-store"),
        )
        .await?;
        if response.status() != StatusCode::OK {
            return Err(ExactPrError::Unresolved);
        }
        const MAX_BYTES: usize = 1024 * 1024;
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| ExactPrError::Unresolved)?
        {
            if chunk.len() > MAX_BYTES - body.len() {
                return Err(ExactPrError::Unresolved);
            }
            body.extend_from_slice(&chunk);
        }
        #[derive(Deserialize)]
        struct ReviewPull {
            number: u64,
            state: String,
            head: PullSide,
            base: PullSide,
        }
        let pull: ReviewPull =
            serde_json::from_slice(&body).map_err(|_| ExactPrError::Unresolved)?;
        let in_repository = |side: &PullSide| {
            side.repo
                .as_ref()
                .is_some_and(|repo| repo.full_name.eq_ignore_ascii_case(repository))
        };
        Ok(pull.number == number
            && matches!(pull.state.as_str(), "open" | "closed")
            && pull.head.sha == expected_head
            && pull.head.branch == expected_branch
            && pull.base.branch == "main"
            && oid(&pull.base.sha)
            && in_repository(&pull.head)
            && in_repository(&pull.base))
    }

    async fn session<'a>(
        &'a self,
        action: ExactCandidatePr<'a>,
    ) -> Result<Session<'a>, ExactPrError> {
        action.validate()?;
        let token = self
            .credentials
            .resolve(&action.plan.repository)
            .await
            .map_err(|_| ExactPrError::Unresolved)?;
        Ok(Session {
            api: &self.api,
            token,
            action,
        })
    }

    pub async fn observe(
        &self,
        action: ExactCandidatePr<'_>,
    ) -> Result<ExactPrState, ExactPrError> {
        self.session(action).await?.observe().await
    }

    /// Revalidate current local authority immediately before each visible
    /// write (creating the branch and creating the PR). A denial stops the
    /// attempt; neither the adapter nor a recovering caller may resend it.
    pub async fn submit_once<F>(
        &self,
        action: ExactCandidatePr<'_>,
        authorize: impl Fn() -> F,
    ) -> Result<(), ExactPrError>
    where
        F: Future<Output = Result<(), ExactPrError>> + Send,
    {
        self.session(action).await?.submit_once(authorize).await
    }
}

impl ExactCandidatePr<'_> {
    fn validate(&self) -> Result<(), ExactPrError> {
        let plan = self.plan;
        let safe_name = |name: &str| {
            !name.is_empty()
                && !name.starts_with('.')
                && !name.ends_with('.')
                && !name.ends_with(".lock")
                && !name.contains("..")
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        if plan.repository.split('/').count() != 2
            || !plan.repository.split('/').all(safe_name)
            || !plan.base_branch.split('/').all(safe_name)
            || !plan.head_branch.starts_with("autofactum/artifact-")
            || !plan.head_branch.split('/').all(safe_name)
            || plan.base_branch == plan.head_branch
            || !oid(self.parent)
            || !oid(self.tree)
            || plan.files.is_empty()
            || self.modes.len() != plan.files.len()
            || plan.files.windows(2).any(|p| p[0].path >= p[1].path)
            || plan.files.iter().any(|file| {
                !matches!(
                    self.modes.get(&file.path).map(String::as_str),
                    Some("100644" | "100755")
                ) || file
                    .path
                    .split('/')
                    .any(|p| matches!(p, "" | "." | "..") || p.eq_ignore_ascii_case(".git"))
                    || file.path.contains(['\\', '\0'])
            })
        {
            return Err(ExactPrError::InvalidAction);
        }
        Ok(())
    }

    fn message(&self) -> String {
        let hex: String = self
            .action_digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        format!(
            "{}\n\n[autofactum:artifact-pr:v1:{hex}]",
            self.plan.commit_message
        )
    }

    fn matches_commit(&self, commit: &CandidateCommit, head: &str) -> bool {
        commit.sha == head
            && matches!(commit.parents.as_slice(), [parent] if parent.sha == self.parent)
            && commit.tree.sha == self.tree
            && commit.message == self.message()
    }
}

fn oid(sha: &str) -> bool {
    sha.len() == 40
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

struct Session<'a> {
    api: &'a HttpGithubWriteApi,
    token: GithubToken,
    action: ExactCandidatePr<'a>,
}

impl Session<'_> {
    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.api.request(
            &self.token,
            method,
            &format!("/repos/{}{}", self.action.plan.repository, path),
        )
    }

    async fn branch(&self, name: &str) -> Result<Option<String>, ExactPrError> {
        let response = send(self.request(Method::GET, &format!("/git/ref/heads/{name}"))).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let reference: CandidateRef = decode(response, StatusCode::OK).await?;
        if !reference.matches(name) {
            return Err(ExactPrError::Unresolved);
        }
        Ok(Some(reference.object.sha))
    }

    async fn base(&self) -> Result<String, ExactPrError> {
        self.branch(&self.action.plan.base_branch)
            .await?
            .ok_or(ExactPrError::Unresolved)
    }

    async fn commit(&self, head: &str) -> Result<CandidateCommit, ExactPrError> {
        decode(
            send(self.request(Method::GET, &format!("/git/commits/{head}"))).await?,
            StatusCode::OK,
        )
        .await
    }

    async fn pulls(&self) -> Result<(Vec<CandidatePull>, Vec<String>), ExactPrError> {
        let plan = self.action.plan;
        let owner = plan
            .repository
            .split_once('/')
            .expect("validated repository")
            .0;
        // Do not filter by base or by open state: retargeted and closed PRs
        // on the reserved head must participate in reconciliation.
        let response = send(self.request(Method::GET, "/pulls").query(&[
            ("state", "all"),
            ("head", &format!("{owner}:{}", plan.head_branch)),
            ("per_page", "100"),
        ]))
        .await?;
        if response.headers().contains_key(reqwest::header::LINK) {
            return Err(ExactPrError::Unresolved);
        }
        let ids = request_ids(&response);
        let pulls: Vec<CandidatePull> = decode(response, StatusCode::OK).await?;
        if pulls.len() >= 100 {
            return Err(ExactPrError::Unresolved);
        }
        Ok((pulls, ids))
    }

    async fn observe(&self) -> Result<ExactPrState, ExactPrError> {
        let plan = self.action.plan;
        let base_sha = self.base().await?;
        let head = self.branch(&plan.head_branch).await?;
        let (pulls, ids) = self.pulls().await?;
        match (head, pulls.as_slice()) {
            (None, []) => Ok(ExactPrState::Absent { base_sha }),
            (Some(head), [pull])
                if base_sha == self.action.parent && pull.matches(self.action, &head) =>
            {
                let commit = self.commit(&head).await?;
                if !self.action.matches_commit(&commit, &head) || !self.refs_match(&head).await? {
                    return Ok(ExactPrState::Conflict);
                }
                Ok(ExactPrState::Present(GithubPullRequestResult {
                    repository: plan.repository.clone(),
                    branch: plan.head_branch.clone(),
                    commit_sha: head,
                    pull_request_number: pull.number,
                    pull_request_url: pull.html_url.clone(),
                    provider_request_ids: ids,
                }))
            }
            _ => Ok(ExactPrState::Conflict),
        }
    }

    async fn require_absent(&self) -> Result<(), ExactPrError> {
        match self.observe().await? {
            ExactPrState::Absent { base_sha } if base_sha == self.action.parent => Ok(()),
            _ => Err(ExactPrError::Drift),
        }
    }

    async fn refs_match(&self, head: &str) -> Result<bool, ExactPrError> {
        Ok(
            self.branch(&self.action.plan.head_branch).await?.as_deref() == Some(head)
                && self.base().await? == self.action.parent,
        )
    }

    async fn post<T: DeserializeOwned>(&self, path: &str, body: Value) -> Result<T, ExactPrError> {
        decode(
            send(self.request(Method::POST, path).json(&body)).await?,
            StatusCode::CREATED,
        )
        .await
    }

    async fn submit_once<F>(&self, authorize: impl Fn() -> F) -> Result<(), ExactPrError>
    where
        F: Future<Output = Result<(), ExactPrError>> + Send,
    {
        let action = self.action;
        let plan = action.plan;
        self.require_absent().await?;
        let parent = self.commit(action.parent).await?;
        if parent.sha != action.parent || !oid(&parent.tree.sha) {
            return Err(ExactPrError::Unresolved);
        }

        if self.base().await? != action.parent {
            return Err(ExactPrError::Drift);
        }
        let mut entries = Vec::with_capacity(plan.files.len());
        for file in &plan.files {
            let blob: ShaResponse = self
                .post(
                    "/git/blobs",
                    json!({
                        "content": STANDARD.encode(file.content.as_bytes()),
                        "encoding": "base64",
                    }),
                )
                .await?;
            if !oid(&blob.sha) {
                return Err(ExactPrError::Unresolved);
            }
            entries.push(json!({
                "path": file.path, "mode": action.modes[&file.path],
                "type": "blob", "sha": blob.sha,
            }));
        }
        let tree: ShaResponse = self
            .post(
                "/git/trees",
                json!({
                    "base_tree": parent.tree.sha, "tree": entries,
                }),
            )
            .await?;
        if tree.sha != action.tree {
            return Err(ExactPrError::Drift);
        }
        let commit: CandidateCommit = self
            .post(
                "/git/commits",
                json!({
                    "tree": action.tree, "parents": [action.parent], "message": action.message(),
                }),
            )
            .await?;
        if !oid(&commit.sha) || !action.matches_commit(&commit, &commit.sha) {
            return Err(ExactPrError::Drift);
        }
        self.require_absent().await?;
        // GitHub cannot atomically compare the base ref and create another
        // ref. Check both immediately before publication and again before PR
        // creation. Only create the reserved head; never update or delete it.
        if self.base().await? != action.parent {
            return Err(ExactPrError::Drift);
        }
        authorize().await?;
        let reference: CandidateRef = self
            .post(
                "/git/refs",
                json!({
                    "ref": format!("refs/heads/{}", plan.head_branch), "sha": commit.sha,
                }),
            )
            .await?;
        if !reference.matches(&plan.head_branch)
            || reference.object.sha != commit.sha
            || !self.pulls().await?.0.is_empty()
            || !self.refs_match(&commit.sha).await?
        {
            return Err(ExactPrError::Drift);
        }

        authorize().await?;
        let pull: CandidatePull = self
            .post(
                "/pulls",
                json!({
                    "title": plan.title, "body": plan.body,
                    "head": plan.head_branch, "base": plan.base_branch,
                }),
            )
            .await?;
        if !pull.matches(action, &commit.sha) {
            return Err(ExactPrError::Drift);
        }
        // Acknowledgement is not a receipt. The caller performs fresh
        // read-only reconciliation against its intended action.
        Ok(())
    }
}

async fn send(request: reqwest::RequestBuilder) -> Result<reqwest::Response, ExactPrError> {
    request.send().await.map_err(|_| ExactPrError::Unresolved)
}

async fn decode<T: DeserializeOwned>(
    response: reqwest::Response,
    expected: StatusCode,
) -> Result<T, ExactPrError> {
    if response.status() != expected {
        return Err(ExactPrError::Unresolved);
    }
    response.json().await.map_err(|_| ExactPrError::Unresolved)
}

#[derive(Deserialize)]
struct CandidateRef {
    #[serde(rename = "ref")]
    name: String,
    object: RefObject,
}

impl CandidateRef {
    fn matches(&self, name: &str) -> bool {
        self.name == format!("refs/heads/{name}")
            && self.object.kind == "commit"
            && oid(&self.object.sha)
    }
}

#[derive(Deserialize)]
struct RefObject {
    #[serde(rename = "type")]
    kind: String,
    sha: String,
}

#[derive(Deserialize)]
struct CandidateCommit {
    sha: String,
    tree: ShaResponse,
    parents: Vec<ShaResponse>,
    message: String,
}

#[derive(Deserialize)]
struct CandidatePull {
    number: u64,
    html_url: String,
    title: String,
    body: Option<String>,
    head: PullSide,
    base: PullSide,
}

impl CandidatePull {
    fn matches(&self, action: ExactCandidatePr<'_>, head: &str) -> bool {
        let plan = action.plan;
        self.number > 0
            && self.title == plan.title
            && self.body.as_deref().unwrap_or_default() == plan.body
            && self.head.matches(&plan.repository, &plan.head_branch, head)
            && self
                .base
                .matches(&plan.repository, &plan.base_branch, action.parent)
            && self.html_url.eq_ignore_ascii_case(&format!(
                "https://github.com/{}/pull/{}",
                plan.repository, self.number
            ))
    }
}

#[derive(Deserialize)]
struct PullSide {
    #[serde(rename = "ref")]
    branch: String,
    sha: String,
    repo: Option<PullRepo>,
}

impl PullSide {
    fn matches(&self, repository: &str, branch: &str, sha: &str) -> bool {
        self.branch == branch
            && self.sha == sha
            && self
                .repo
                .as_ref()
                .is_some_and(|repo| repo.full_name.eq_ignore_ascii_case(repository))
    }
}

#[derive(Deserialize)]
struct PullRepo {
    full_name: String,
}

#[cfg(test)]
mod tests;
