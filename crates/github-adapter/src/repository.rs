use std::sync::Arc;

use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Client, Method, StatusCode};
use serde::Deserialize;
use thiserror::Error;

use crate::{
    GithubAdapterError, GithubIssue, GithubIssueIntake, GithubOutputError,
    GithubTargetPublicationCredential, GithubWorkflowSourceCredential, HttpGithubApi,
    ImportOutcome,
};
use autofactum_domain::RunId;
use autofactum_storage::PgRunRepository;

#[derive(Clone)]
pub struct CredentialedGithubIssueIntake<C> {
    credentials: Arc<C>,
    repository: PgRunRepository,
    factory_floor_base_url: String,
    #[cfg(feature = "docker-review-rehearsal")]
    base_url: Option<u16>,
}

impl<C: GithubTargetPublicationCredential> CredentialedGithubIssueIntake<C> {
    #[must_use]
    pub fn new(
        credentials: Arc<C>,
        repository: PgRunRepository,
        factory_floor_base_url: String,
    ) -> Self {
        Self {
            credentials,
            repository,
            factory_floor_base_url,
            #[cfg(feature = "docker-review-rehearsal")]
            base_url: None,
        }
    }

    #[cfg(feature = "docker-review-rehearsal")]
    #[doc(hidden)]
    pub fn with_loopback_fixture(mut self, port: u16) -> Self {
        self.base_url = Some(port);
        self
    }

    async fn intake(
        &self,
        repository: &str,
    ) -> Result<GithubIssueIntake<HttpGithubApi>, GithubAdapterError> {
        let token = self.credentials.resolve(repository).await?;
        let api = HttpGithubApi::new(token.expose().to_owned())?;
        #[cfg(feature = "docker-review-rehearsal")]
        let api = match self.base_url {
            Some(port) => api.with_loopback_fixture(port),
            None => api,
        };
        let api = Arc::new(api);
        Ok(GithubIssueIntake::new(
            api,
            self.repository.clone(),
            self.factory_floor_base_url.clone(),
        ))
    }

    pub async fn ready_issues(
        &self,
        repository: &str,
    ) -> Result<Vec<GithubIssue>, GithubAdapterError> {
        self.intake(repository)
            .await?
            .ready_issues(repository)
            .await
    }

    pub async fn import(
        &self,
        repository: &str,
        issue: &GithubIssue,
        run_id: RunId,
    ) -> Result<ImportOutcome, GithubAdapterError> {
        self.intake(repository)
            .await?
            .import(repository, issue, run_id)
            .await
    }
}

#[derive(Clone)]
pub struct GithubRepositoryReader<C> {
    client: Client,
    credentials: Arc<C>,
    base_url: String,
}

impl<C: GithubWorkflowSourceCredential> GithubRepositoryReader<C> {
    pub fn new(credentials: Arc<C>) -> Result<Self, GithubRepositoryError> {
        Ok(Self {
            client: Client::builder().user_agent("autofactum/0.1").build()?,
            credentials,
            base_url: "https://api.github.com".into(),
        })
    }

    pub fn with_base_url(mut self, base_url: String) -> Self {
        self.base_url = base_url;
        self
    }

    pub async fn resolve_commit(
        &self,
        repository: &str,
        reference: &str,
    ) -> Result<String, GithubRepositoryError> {
        let response: CommitResponse = self
            .json(
                repository,
                Method::GET,
                &format!("/repos/{repository}/commits/{reference}"),
                &[],
            )
            .await?;
        if response.sha.len() != 40 || !response.sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(GithubRepositoryError::InvalidResponse);
        }
        Ok(response.sha)
    }

    pub async fn read_text(
        &self,
        repository: &str,
        path: &str,
        commit: &str,
    ) -> Result<String, GithubRepositoryError> {
        if path.is_empty() || path.starts_with('/') || path.split('/').any(|part| part == "..") {
            return Err(GithubRepositoryError::InvalidPath);
        }
        let response: ContentResponse = self
            .json(
                repository,
                Method::GET,
                &format!("/repos/{repository}/contents/{path}"),
                &[("ref", commit)],
            )
            .await?;
        if response.encoding != "base64" || response.content.len() > 2 * 1024 * 1024 {
            return Err(GithubRepositoryError::InvalidResponse);
        }
        let bytes = STANDARD.decode(response.content.replace('\n', ""))?;
        if bytes.len() > 1024 * 1024 {
            return Err(GithubRepositoryError::ContentTooLarge);
        }
        String::from_utf8(bytes).map_err(|_| GithubRepositoryError::NonUtf8)
    }

    async fn json<T: serde::de::DeserializeOwned>(
        &self,
        repository: &str,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, GithubRepositoryError> {
        let token = self.credentials.resolve(repository).await?;
        let response = self
            .client
            .request(method, format!("{}{}", self.base_url, path))
            .bearer_auth(token.expose())
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .query(query)
            .send()
            .await?;
        let status = response.status();
        if !status.is_success() {
            return Err(GithubRepositoryError::Github {
                status,
                body: response.text().await.unwrap_or_default(),
            });
        }
        response.json().await.map_err(GithubRepositoryError::Http)
    }
}

#[derive(Debug, Deserialize)]
struct CommitResponse {
    sha: String,
}

#[derive(Debug, Deserialize)]
struct ContentResponse {
    content: String,
    encoding: String,
}

#[derive(Debug, Error)]
pub enum GithubRepositoryError {
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error(transparent)]
    Credentials(#[from] GithubOutputError),
    #[error(transparent)]
    Base64(#[from] base64::DecodeError),
    #[error("GitHub returned {status}: {body}")]
    Github { status: StatusCode, body: String },
    #[error("repository path is invalid")]
    InvalidPath,
    #[error("GitHub repository response is invalid")]
    InvalidResponse,
    #[error("repository content exceeds the one MiB bundle limit")]
    ContentTooLarge,
    #[error("repository content is not UTF-8")]
    NonUtf8,
}
