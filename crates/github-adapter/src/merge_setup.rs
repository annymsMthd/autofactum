use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use autofactum_storage::{
    GithubMergeAppCandidateRecord, GithubMergeAppConnectionRecord, PgRunRepository, StoreError,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::Mutex;

use crate::{
    GithubAppConfig, GithubAppCredentialProvider, GithubCredentialProvider, GithubOutputError,
    GithubToken,
    github_app::{sign_app_jwt, unix_timestamp},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GithubMergeConfigure {
    pub app_id: u64,
    pub app_slug: String,
    pub installation_id: u64,
    pub repositories: Vec<String>,
    pub private_key: String,
}

#[derive(Debug, Serialize)]
pub struct GithubMergeSettings {
    pub status: &'static str,
    pub app_slug: Option<String>,
    pub installation_id: Option<i64>,
    pub repositories: Vec<String>,
    pub provider_subject: Option<String>,
    pub available_repositories: Vec<String>,
}

const SETUP_STATE_LIFETIME_SECONDS: i32 = 10 * 60;
const CANDIDATE_LIFETIME_SECONDS: i32 = 60 * 60;

#[derive(Debug, Serialize)]
pub struct GithubMergeManifestStart {
    pub action_url: String,
    pub manifest: String,
}
#[derive(Debug, Serialize)]
pub struct GithubMergeManifestCompletion {
    pub install_url: String,
    pub return_origin: String,
}

#[derive(Clone)]
pub struct GithubMergeSetupService {
    repository: PgRunRepository,
    secret_path: PathBuf,
    api_base_url: String,
    web_base_url: String,
    client: Client,
}

impl GithubMergeSetupService {
    pub fn new(
        repository: PgRunRepository,
        secret_path: PathBuf,
    ) -> Result<Self, GithubMergeSetupError> {
        Ok(Self {
            repository,
            secret_path,
            api_base_url: "https://api.github.com".into(),
            web_base_url: "https://github.com".into(),
            client: Client::builder()
                .user_agent("autofactum/0.1")
                .build()
                .map_err(|_| GithubMergeSetupError::Http)?,
        })
    }

    #[must_use]
    pub fn with_api_base_url(mut self, api_base_url: String) -> Self {
        self.api_base_url = api_base_url.trim_end_matches('/').into();
        self
    }

    #[must_use]
    pub fn with_base_urls(mut self, api_base_url: String, web_base_url: String) -> Self {
        self.api_base_url = api_base_url.trim_end_matches('/').into();
        self.web_base_url = web_base_url.trim_end_matches('/').into();
        self
    }

    pub async fn begin(
        &self,
        origin: &str,
    ) -> Result<GithubMergeManifestStart, GithubMergeSetupError> {
        let origin = normalized_origin(origin)?;
        let mut bytes = [0_u8; 32];
        OsRng.fill_bytes(&mut bytes);
        let state = URL_SAFE_NO_PAD.encode(bytes);
        let digest: [u8; 32] = Sha256::digest(state.as_bytes()).into();
        self.repository
            .create_github_merge_setup_state(&digest, &origin, SETUP_STATE_LIFETIME_SECONDS)
            .await?;
        let host = Url::parse(&origin)
            .map_err(|_| GithubMergeSetupError::InvalidOrigin)?
            .host_str()
            .ok_or(GithubMergeSetupError::InvalidOrigin)?
            .replace(['.', ':'], "-");
        let manifest = json!({
            "name": format!("Autofactum merge {host} {}", &state[..8]),
            "url": origin,
            "redirect_url": format!("{origin}/v1/github/merge-setup/callback"),
            "setup_url": format!("{origin}/v1/github/merge-setup/install"),
            "public": false,
            "default_permissions": merge_permissions(),
            "default_events": []
        });
        Ok(GithubMergeManifestStart {
            action_url: format!("{}/settings/apps/new?state={state}", self.web_base_url),
            manifest: serde_json::to_string(&manifest)
                .map_err(|_| GithubMergeSetupError::InvalidResponse)?,
        })
    }

    pub async fn complete_manifest(
        &self,
        state: &str,
        code: &str,
    ) -> Result<GithubMergeManifestCompletion, GithubMergeSetupError> {
        if state.is_empty() || code.is_empty() {
            return Err(GithubMergeSetupError::InvalidSetupState);
        }
        let digest: [u8; 32] = Sha256::digest(state.as_bytes()).into();
        let origin = self
            .repository
            .consume_github_merge_setup_state(&digest)
            .await?
            .ok_or(GithubMergeSetupError::InvalidSetupState)?;
        let response = self
            .client
            .post(format!(
                "{}/app-manifests/{code}/conversions",
                self.api_base_url
            ))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await
            .map_err(|_| GithubMergeSetupError::Http)?;
        if response.status() != StatusCode::CREATED {
            return Err(GithubMergeSetupError::VerificationRejected(
                response.status().as_u16(),
            ));
        }
        let converted = response
            .json::<ManifestConversion>()
            .await
            .map_err(|_| GithubMergeSetupError::InvalidResponse)?;
        if converted.id == 0 || converted.slug.is_empty() || converted.pem.is_empty() {
            return Err(GithubMergeSetupError::InvalidResponse);
        }
        self.reject_ordinary_identity(converted.id, &converted.slug)
            .await?;
        self.cleanup_pending_files();
        let suffix = random_suffix();
        let path = self.candidate_path(&suffix);
        write_secret(&path, converted.pem.as_bytes())?;
        if let Err(error) = self.verify_app(converted.id, &converted.slug, &path).await {
            let _ = std::fs::remove_file(&path);
            return Err(error);
        }
        if let Some(previous) = self.repository.load_github_merge_app_candidate().await? {
            let old = self.candidate_path(&previous.secret_suffix);
            if old != path {
                let _ = std::fs::remove_file(old);
            }
        }
        let candidate = GithubMergeAppCandidateRecord {
            app_id: i64::try_from(converted.id)
                .map_err(|_| GithubMergeSetupError::InvalidResponse)?,
            app_slug: converted.slug.clone(),
            installation_id: None,
            pem_sha256: Sha256::digest(converted.pem.as_bytes()).into(),
            secret_suffix: suffix,
        };
        if let Err(error) = self
            .repository
            .save_github_merge_app_candidate(&candidate, CANDIDATE_LIFETIME_SECONDS)
            .await
        {
            let _ = std::fs::remove_file(path);
            return Err(error.into());
        }
        Ok(GithubMergeManifestCompletion {
            install_url: format!(
                "{}/apps/{}/installations/new",
                self.web_base_url, converted.slug
            ),
            return_origin: origin,
        })
    }

    pub async fn verify_installation(
        &self,
        installation_id: u64,
    ) -> Result<(), GithubMergeSetupError> {
        let mut candidate = self.candidate().await?;
        let app_id =
            u64::try_from(candidate.app_id).map_err(|_| GithubMergeSetupError::InvalidResponse)?;
        self.verify_installation_remote(
            app_id,
            installation_id,
            &self.candidate_path(&candidate.secret_suffix),
        )
        .await?;
        candidate.installation_id = Some(
            i64::try_from(installation_id).map_err(|_| GithubMergeSetupError::InvalidResponse)?,
        );
        self.repository
            .set_github_merge_candidate_installation(candidate.installation_id.unwrap())
            .await?;
        self.management_token(&candidate).await?;
        Ok(())
    }

    pub async fn available_repositories(&self) -> Result<Vec<String>, GithubMergeSetupError> {
        let candidate = self.candidate().await?;
        let token = self.management_token(&candidate).await?;
        let response = self
            .client
            .get(format!(
                "{}/installation/repositories?per_page=100",
                self.api_base_url
            ))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| GithubMergeSetupError::Http)?;
        if response.status() != StatusCode::OK {
            return Err(GithubMergeSetupError::VerificationRejected(
                response.status().as_u16(),
            ));
        }
        let body = response
            .json::<RepositoryList>()
            .await
            .map_err(|_| GithubMergeSetupError::InvalidResponse)?;
        if body.total_count > body.repositories.len() {
            return Err(GithubMergeSetupError::TooManyRepositories);
        }
        let mut names = body
            .repositories
            .into_iter()
            .map(|r| r.full_name)
            .collect::<Vec<_>>();
        names.sort();
        names.dedup();
        Ok(names)
    }

    pub async fn set_repositories(
        &self,
        repositories: Vec<String>,
    ) -> Result<(), GithubMergeSetupError> {
        let selected = repositories.into_iter().collect::<BTreeSet<_>>();
        if selected.is_empty() {
            return Err(GithubMergeSetupError::RepositorySelectionRequired);
        }
        let available = self
            .available_repositories()
            .await?
            .into_iter()
            .collect::<BTreeSet<_>>();
        if !selected.is_subset(&available) {
            return Err(GithubMergeSetupError::RepositoryNotInstalled);
        }
        let candidate = self.candidate().await?;
        let installation_id = candidate
            .installation_id
            .ok_or(GithubMergeSetupError::InstallationRequired)?;
        self.reject_ordinary_identity(
            u64::try_from(candidate.app_id).map_err(|_| GithubMergeSetupError::InvalidResponse)?,
            &candidate.app_slug,
        )
        .await?;
        let staged = self.candidate_path(&candidate.secret_suffix);
        let connection = GithubMergeAppConnectionRecord {
            app_id: candidate.app_id,
            app_slug: candidate.app_slug.clone(),
            installation_id,
            repositories: selected.into_iter().collect(),
            provider_subject: format!("{}[bot]", candidate.app_slug),
            pem_sha256: candidate.pem_sha256,
        };
        let backup = self
            .secret_path
            .with_extension(format!("backup-{}", random_suffix()));
        let had_existing = self.secret_path.exists();
        if had_existing {
            std::fs::rename(&self.secret_path, &backup)?;
        }
        if let Err(error) = std::fs::rename(&staged, &self.secret_path) {
            if had_existing {
                let _ = std::fs::rename(&backup, &self.secret_path);
            }
            return Err(error.into());
        }
        if let Err(error) = self
            .repository
            .save_github_merge_app_connection(&connection)
            .await
        {
            let _ = std::fs::rename(&self.secret_path, &staged);
            if had_existing {
                let _ = std::fs::rename(&backup, &self.secret_path);
            }
            return Err(error.into());
        }
        if had_existing {
            let _ = std::fs::remove_file(backup);
        }
        self.repository.delete_github_merge_app_candidate().await?;
        Ok(())
    }

    pub async fn configure(
        &self,
        request: GithubMergeConfigure,
    ) -> Result<(), GithubMergeSetupError> {
        let repositories = request.repositories.into_iter().collect::<BTreeSet<_>>();
        if request.app_id == 0
            || request.installation_id == 0
            || request.app_slug.trim().is_empty()
            || repositories.is_empty()
            || request.private_key.trim().is_empty()
            || repositories
                .iter()
                .any(|repository| !valid_repository(repository))
        {
            return Err(GithubMergeSetupError::InvalidConfiguration);
        }
        let staged = self
            .secret_path
            .with_extension(format!("pending-{}", random_suffix()));
        write_secret(&staged, request.private_key.as_bytes())?;
        let result = self
            .verify_remote(
                request.app_id,
                &request.app_slug,
                request.installation_id,
                &repositories,
                &staged,
            )
            .await;
        if let Err(error) = result {
            let _ = std::fs::remove_file(&staged);
            return Err(error);
        }
        let fingerprint: [u8; 32] = Sha256::digest(request.private_key.as_bytes()).into();
        let connection = GithubMergeAppConnectionRecord {
            app_id: i64::try_from(request.app_id)
                .map_err(|_| GithubMergeSetupError::InvalidConfiguration)?,
            app_slug: request.app_slug.clone(),
            installation_id: i64::try_from(request.installation_id)
                .map_err(|_| GithubMergeSetupError::InvalidConfiguration)?,
            repositories: repositories.into_iter().collect(),
            provider_subject: format!("{}[bot]", request.app_slug),
            pem_sha256: fingerprint,
        };
        let backup = self
            .secret_path
            .with_extension(format!("backup-{}", random_suffix()));
        let had_existing = self.secret_path.exists();
        if had_existing {
            std::fs::rename(&self.secret_path, &backup)
                .map_err(|_| GithubMergeSetupError::SecretStorage)?;
        }
        if let Err(error) = std::fs::rename(&staged, &self.secret_path) {
            if had_existing {
                let _ = std::fs::rename(&backup, &self.secret_path);
            }
            return Err(GithubMergeSetupError::Io(error));
        }
        if let Err(error) = self
            .repository
            .save_github_merge_app_connection(&connection)
            .await
        {
            let _ = std::fs::remove_file(&self.secret_path);
            if had_existing {
                let _ = std::fs::rename(&backup, &self.secret_path);
            }
            return Err(GithubMergeSetupError::Storage(error));
        }
        if had_existing {
            let _ = std::fs::remove_file(backup);
        }
        Ok(())
    }

    pub async fn settings(&self) -> Result<GithubMergeSettings, GithubMergeSetupError> {
        if let Some(candidate) = self.repository.load_github_merge_app_candidate().await? {
            let available_repositories = if candidate.installation_id.is_some() {
                self.available_repositories().await?
            } else {
                Vec::new()
            };
            return Ok(GithubMergeSettings {
                status: if candidate.installation_id.is_some() {
                    "repository_selection_required"
                } else {
                    "installation_required"
                },
                app_slug: Some(candidate.app_slug),
                installation_id: candidate.installation_id,
                repositories: Vec::new(),
                provider_subject: None,
                available_repositories,
            });
        }
        let Some(connection) = self.repository.load_github_merge_app_connection().await? else {
            return Ok(GithubMergeSettings {
                status: "not_configured",
                app_slug: None,
                installation_id: None,
                repositories: Vec::new(),
                provider_subject: None,
                available_repositories: Vec::new(),
            });
        };
        let status = if self.secret_path.exists() {
            "ready"
        } else {
            "invalid"
        };
        Ok(GithubMergeSettings {
            status,
            app_slug: Some(connection.app_slug),
            installation_id: Some(connection.installation_id),
            repositories: connection.repositories,
            provider_subject: Some(connection.provider_subject),
            available_repositories: Vec::new(),
        })
    }

    pub async fn disconnect(&self) -> Result<(), GithubMergeSetupError> {
        self.cleanup_pending_files();
        if let Some(candidate) = self.repository.load_github_merge_app_candidate().await? {
            let _ = std::fs::remove_file(self.candidate_path(&candidate.secret_suffix));
        }
        self.repository.delete_github_merge_app_candidate().await?;
        self.repository.delete_github_merge_app_connection().await?;
        if self.secret_path.exists() {
            std::fs::remove_file(&self.secret_path)
                .map_err(|_| GithubMergeSetupError::SecretStorage)?;
        }
        Ok(())
    }

    async fn candidate(&self) -> Result<GithubMergeAppCandidateRecord, GithubMergeSetupError> {
        self.repository
            .load_github_merge_app_candidate()
            .await?
            .ok_or(GithubMergeSetupError::NotConfigured)
    }

    fn candidate_path(&self, suffix: &str) -> PathBuf {
        self.secret_path.with_extension(format!("pending-{suffix}"))
    }

    fn cleanup_pending_files(&self) {
        let Some(parent) = self.secret_path.parent() else {
            return;
        };
        let Some(name) = self.secret_path.file_stem().and_then(|name| name.to_str()) else {
            return;
        };
        let prefix = format!("{name}.pending-");
        let Ok(entries) = std::fs::read_dir(parent) else {
            return;
        };
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_str()
                .is_some_and(|candidate| candidate.starts_with(&prefix))
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    async fn reject_ordinary_identity(
        &self,
        app_id: u64,
        slug: &str,
    ) -> Result<(), GithubMergeSetupError> {
        if let Some(ordinary) = self.repository.load_github_app_connection().await?
            && (ordinary.app_id == i64::try_from(app_id).unwrap_or(-1) || ordinary.app_slug == slug)
        {
            return Err(GithubMergeSetupError::IdentityConflict);
        }
        Ok(())
    }

    async fn verify_app(
        &self,
        app_id: u64,
        slug: &str,
        path: &Path,
    ) -> Result<(), GithubMergeSetupError> {
        let key = std::fs::read(path).map_err(|_| GithubMergeSetupError::SecretStorage)?;
        let jwt = sign_app_jwt(app_id, &key, unix_timestamp()?)?;
        let response = self
            .client
            .get(format!("{}/app", self.api_base_url))
            .bearer_auth(jwt)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await
            .map_err(|_| GithubMergeSetupError::Http)?;
        if response.status() != StatusCode::OK {
            return Err(GithubMergeSetupError::VerificationRejected(
                response.status().as_u16(),
            ));
        }
        let app = response
            .json::<VerifiedApp>()
            .await
            .map_err(|_| GithubMergeSetupError::InvalidResponse)?;
        if app.id != app_id || app.slug != slug {
            return Err(GithubMergeSetupError::IdentityMismatch);
        }
        Ok(())
    }

    async fn verify_installation_remote(
        &self,
        app_id: u64,
        installation_id: u64,
        path: &Path,
    ) -> Result<(), GithubMergeSetupError> {
        let key = std::fs::read(path).map_err(|_| GithubMergeSetupError::SecretStorage)?;
        let jwt = sign_app_jwt(app_id, &key, unix_timestamp()?)?;
        let response = self
            .client
            .get(format!(
                "{}/app/installations/{installation_id}",
                self.api_base_url
            ))
            .bearer_auth(jwt)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await
            .map_err(|_| GithubMergeSetupError::Http)?;
        if response.status() != StatusCode::OK {
            return Err(GithubMergeSetupError::VerificationRejected(
                response.status().as_u16(),
            ));
        }
        let installation = response
            .json::<VerifiedInstallation>()
            .await
            .map_err(|_| GithubMergeSetupError::InvalidResponse)?;
        if installation.id != installation_id || installation.app_id != app_id {
            return Err(GithubMergeSetupError::IdentityMismatch);
        }
        Ok(())
    }

    async fn management_token(
        &self,
        candidate: &GithubMergeAppCandidateRecord,
    ) -> Result<String, GithubMergeSetupError> {
        let installation_id = candidate
            .installation_id
            .ok_or(GithubMergeSetupError::InstallationRequired)?;
        let key = std::fs::read(self.candidate_path(&candidate.secret_suffix))
            .map_err(|_| GithubMergeSetupError::SecretStorage)?;
        let jwt = sign_app_jwt(
            u64::try_from(candidate.app_id).map_err(|_| GithubMergeSetupError::InvalidResponse)?,
            &key,
            unix_timestamp()?,
        )?;
        let response = self
            .client
            .post(format!(
                "{}/app/installations/{installation_id}/access_tokens",
                self.api_base_url
            ))
            .bearer_auth(jwt)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .json(&json!({"permissions": merge_permissions()}))
            .send()
            .await
            .map_err(|_| GithubMergeSetupError::Http)?;
        if response.status() != StatusCode::CREATED {
            return Err(GithubMergeSetupError::VerificationRejected(
                response.status().as_u16(),
            ));
        }
        let token = response
            .json::<ManagementTokenResponse>()
            .await
            .map_err(|_| GithubMergeSetupError::InvalidResponse)?;
        if token.token.is_empty() || token.permissions != merge_permissions() {
            return Err(GithubMergeSetupError::PermissionMismatch);
        }
        Ok(token.token)
    }

    async fn verify_remote(
        &self,
        app_id: u64,
        app_slug: &str,
        installation_id: u64,
        repositories: &BTreeSet<String>,
        secret_path: &Path,
    ) -> Result<(), GithubMergeSetupError> {
        let private_key =
            std::fs::read(secret_path).map_err(|_| GithubMergeSetupError::SecretStorage)?;
        let jwt = sign_app_jwt(app_id, &private_key, unix_timestamp()?)?;
        let app = self
            .client
            .get(format!("{}/app", self.api_base_url))
            .bearer_auth(&jwt)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await
            .map_err(|_| GithubMergeSetupError::Http)?;
        if app.status() != StatusCode::OK {
            return Err(GithubMergeSetupError::VerificationRejected(
                app.status().as_u16(),
            ));
        }
        let app = app
            .json::<VerifiedApp>()
            .await
            .map_err(|_| GithubMergeSetupError::InvalidResponse)?;
        if app.id != app_id || app.slug != app_slug {
            return Err(GithubMergeSetupError::IdentityMismatch);
        }
        let installation = self
            .client
            .get(format!(
                "{}/app/installations/{installation_id}",
                self.api_base_url
            ))
            .bearer_auth(jwt)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await
            .map_err(|_| GithubMergeSetupError::Http)?;
        if installation.status() != StatusCode::OK {
            return Err(GithubMergeSetupError::VerificationRejected(
                installation.status().as_u16(),
            ));
        }
        let installation = installation
            .json::<VerifiedInstallation>()
            .await
            .map_err(|_| GithubMergeSetupError::InvalidResponse)?;
        if installation.id != installation_id || installation.app_id != app_id {
            return Err(GithubMergeSetupError::IdentityMismatch);
        }
        let mut config = GithubAppConfig::new(
            app_id,
            installation_id,
            repositories.iter().cloned(),
            secret_path.to_owned(),
        )
        .with_permissions(merge_permissions());
        config.api_base_url = self.api_base_url.clone();
        let provider = GithubAppCredentialProvider::new(config)?;
        provider.health(provider.first_repository()).await?;
        Ok(())
    }
}

#[derive(Clone)]
pub struct StoredGithubMergeCredentialProvider {
    repository: PgRunRepository,
    secret_path: PathBuf,
    api_base_url: String,
    cache: Arc<Mutex<Option<MergeProviderCache>>>,
}

impl StoredGithubMergeCredentialProvider {
    pub fn new(repository: PgRunRepository, secret_path: PathBuf) -> Self {
        Self {
            repository,
            secret_path,
            api_base_url: "https://api.github.com".into(),
            cache: Arc::new(Mutex::new(None)),
        }
    }

    #[must_use]
    pub fn with_api_base_url(mut self, api_base_url: String) -> Self {
        self.api_base_url = api_base_url;
        self
    }

    pub async fn provider_subject(&self) -> Result<String, GithubOutputError> {
        self.repository
            .load_github_merge_app_connection()
            .await
            .map_err(GithubOutputError::Storage)?
            .map(|connection| connection.provider_subject)
            .ok_or(GithubOutputError::CredentialResolution)
    }

    async fn provider(&self) -> Result<GithubAppCredentialProvider, GithubOutputError> {
        let connection = self
            .repository
            .load_github_merge_app_connection()
            .await
            .map_err(GithubOutputError::Storage)?
            .ok_or(GithubOutputError::CredentialResolution)?;
        let mut cache = self.cache.lock().await;
        if let Some(cached) = cache.as_ref()
            && cached.connection == connection
        {
            return Ok(cached.provider.clone());
        }
        let mut config = GithubAppConfig::new(
            u64::try_from(connection.app_id)
                .map_err(|_| GithubOutputError::CredentialResolution)?,
            u64::try_from(connection.installation_id)
                .map_err(|_| GithubOutputError::CredentialResolution)?,
            connection.repositories.clone(),
            self.secret_path.clone(),
        )
        .with_permissions(merge_permissions());
        config.api_base_url = self.api_base_url.clone();
        let provider = GithubAppCredentialProvider::new(config)
            .map_err(|_| GithubOutputError::CredentialResolution)?;
        *cache = Some(MergeProviderCache {
            connection,
            provider: provider.clone(),
        });
        Ok(provider)
    }
}

impl GithubCredentialProvider for StoredGithubMergeCredentialProvider {
    async fn resolve(&self, repository: &str) -> Result<GithubToken, GithubOutputError> {
        self.provider().await?.resolve(repository).await
    }
}

struct MergeProviderCache {
    connection: GithubMergeAppConnectionRecord,
    provider: GithubAppCredentialProvider,
}

fn merge_permissions() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("checks".into(), "read".into()),
        ("contents".into(), "write".into()),
        ("metadata".into(), "read".into()),
        ("pull_requests".into(), "write".into()),
    ])
}

fn valid_repository(value: &str) -> bool {
    let parts = value.split('/').collect::<Vec<_>>();
    parts.len() == 2
        && parts.iter().all(|part| !part.is_empty())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-_/".contains(&byte))
}

fn write_secret(path: &Path, secret: &[u8]) -> Result<(), GithubMergeSetupError> {
    let parent = path.parent().ok_or(GithubMergeSetupError::SecretStorage)?;
    std::fs::create_dir_all(parent).map_err(|_| GithubMergeSetupError::SecretStorage)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| GithubMergeSetupError::SecretStorage)?;
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = options
        .open(path)
        .map_err(|_| GithubMergeSetupError::SecretStorage)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|_| GithubMergeSetupError::SecretStorage)?;
    }
    file.write_all(secret)
        .and_then(|()| file.sync_all())
        .map_err(|_| GithubMergeSetupError::SecretStorage)
}

fn random_suffix() -> String {
    let mut bytes = [0_u8; 8];
    OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[derive(Deserialize)]
struct VerifiedApp {
    id: u64,
    slug: String,
}

#[derive(Deserialize)]
struct VerifiedInstallation {
    id: u64,
    app_id: u64,
}

#[derive(Deserialize)]
struct ManifestConversion {
    id: u64,
    slug: String,
    pem: String,
}
#[derive(Deserialize)]
struct ManagementTokenResponse {
    token: String,
    permissions: BTreeMap<String, String>,
}
#[derive(Deserialize)]
struct RepositoryList {
    total_count: usize,
    repositories: Vec<RepositorySummary>,
}
#[derive(Deserialize)]
struct RepositorySummary {
    full_name: String,
}

fn normalized_origin(origin: &str) -> Result<String, GithubMergeSetupError> {
    let parsed = Url::parse(origin).map_err(|_| GithubMergeSetupError::InvalidOrigin)?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || parsed.username() != ""
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed.path() != "/"
    {
        return Err(GithubMergeSetupError::InvalidOrigin);
    }
    Ok(origin.trim_end_matches('/').to_owned())
}

#[derive(Debug, Error)]
pub enum GithubMergeSetupError {
    #[error("GitHub merge App setup origin is invalid")]
    InvalidOrigin,
    #[error("GitHub merge App setup state is invalid, expired, or already used")]
    InvalidSetupState,
    #[error("GitHub merge App is not configured")]
    NotConfigured,
    #[error("GitHub merge App installation is required")]
    InstallationRequired,
    #[error("at least one repository must be selected")]
    RepositorySelectionRequired,
    #[error("selected repository is not installed")]
    RepositoryNotInstalled,
    #[error("GitHub merge App must use a distinct identity")]
    IdentityConflict,
    #[error("GitHub merge App permissions do not exactly match the required set")]
    PermissionMismatch,
    #[error("GitHub installation has more than 100 repositories")]
    TooManyRepositories,
    #[error("GitHub merge App configuration is invalid")]
    InvalidConfiguration,
    #[error("GitHub merge App verification failed")]
    Http,
    #[error("GitHub rejected merge App verification with status {0}")]
    VerificationRejected(u16),
    #[error("GitHub merge App identity did not match")]
    IdentityMismatch,
    #[error("GitHub returned an invalid merge App response")]
    InvalidResponse,
    #[error("GitHub merge App secret storage failed")]
    SecretStorage,
    #[error("GitHub merge App secret storage failed")]
    Io(#[from] std::io::Error),
    #[error("GitHub merge App storage failed")]
    Storage(#[from] StoreError),
    #[error("GitHub merge App credential validation failed")]
    Credential(#[from] crate::GithubAppCredentialError),
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use axum::{
        Json, Router,
        extract::State,
        http::{HeaderMap, StatusCode},
        routing::{get, post},
    };
    use rand::thread_rng;
    use rsa::{
        RsaPrivateKey,
        pkcs8::{EncodePrivateKey, LineEnding},
    };
    use serde_json::{Value, json};
    use sqlx::PgPool;

    use super::{GithubMergeConfigure, GithubMergeSetupService};
    use autofactum_storage::PgRunRepository;

    #[derive(Clone)]
    struct MockGithub {
        token_calls: Arc<AtomicUsize>,
        pem: Arc<String>,
    }

    fn assert_bearer_jwt(headers: &HeaderMap) {
        let authorization = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap();
        let jwt = authorization.strip_prefix("Bearer ").unwrap();
        assert_eq!(jwt.split('.').count(), 3);
    }

    async fn app(headers: HeaderMap) -> Json<Value> {
        assert_bearer_jwt(&headers);
        Json(json!({"id": 456, "slug": "autofactum-merge-test"}))
    }

    async fn installation(headers: HeaderMap) -> Json<Value> {
        assert_bearer_jwt(&headers);
        Json(json!({"id": 789, "app_id": 456}))
    }

    async fn token(
        State(state): State<MockGithub>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        assert_bearer_jwt(&headers);
        if let Some(repositories) = body.get("repositories") {
            assert_eq!(repositories, &json!(["autofactum"]));
        }
        assert_eq!(
            body["permissions"],
            json!({
                "checks": "read",
                "contents": "write",
                "metadata": "read",
                "pull_requests": "write"
            })
        );
        state.token_calls.fetch_add(1, Ordering::SeqCst);
        (
            StatusCode::CREATED,
            Json(json!({
                "token": "ephemeral-merge-token",
                "expires_at": "2099-01-01T00:00:00Z",
                "permissions": {
                    "checks": "read",
                    "contents": "write",
                    "metadata": "read",
                    "pull_requests": "write"
                }
            })),
        )
    }

    async fn convert_manifest(State(state): State<MockGithub>) -> (StatusCode, Json<Value>) {
        (
            StatusCode::CREATED,
            Json(json!({
                "id": 456, "slug": "autofactum-merge-test", "pem": state.pem.as_str()
            })),
        )
    }

    async fn repositories(headers: HeaderMap) -> Json<Value> {
        assert_eq!(
            headers.get("authorization").unwrap(),
            "Bearer ephemeral-merge-token"
        );
        Json(json!({
            "total_count": 2,
            "repositories": [
                {"full_name": "annymsMthd/autofactum"},
                {"full_name": "annymsMthd/another"}
            ]
        }))
    }

    async fn mock_github() -> (String, Arc<AtomicUsize>) {
        let token_calls = Arc::new(AtomicUsize::new(0));
        let pem = Arc::new(private_key());
        let app = Router::new()
            .route(
                "/app-manifests/test-code/conversions",
                post(convert_manifest),
            )
            .route("/app", get(app))
            .route("/app/installations/789", get(installation))
            .route("/app/installations/789/access_tokens", post(token))
            .route("/installation/repositories", get(repositories))
            .with_state(MockGithub {
                token_calls: token_calls.clone(),
                pem,
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}"), token_calls)
    }

    fn private_key() -> String {
        RsaPrivateKey::new(&mut thread_rng(), 2048)
            .unwrap()
            .to_pkcs8_pem(LineEnding::LF)
            .unwrap()
            .to_string()
    }

    fn configuration(private_key: String) -> GithubMergeConfigure {
        GithubMergeConfigure {
            app_id: 456,
            app_slug: "autofactum-merge-test".into(),
            installation_id: 789,
            repositories: vec!["annymsMthd/autofactum".into()],
            private_key,
        }
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn configures_rotates_and_disconnects_without_persisting_private_key(pool: PgPool) {
        let (base_url, token_calls) = mock_github().await;
        let directory = tempfile::tempdir().unwrap();
        let secret_path = directory.path().join("secrets/github-merge-app.pem");
        let repository = PgRunRepository::new(pool);
        let service = GithubMergeSetupService::new(repository.clone(), secret_path.clone())
            .unwrap()
            .with_api_base_url(base_url);

        let first_key = private_key();
        service
            .configure(configuration(first_key.clone()))
            .await
            .unwrap();
        let first = repository
            .load_github_merge_app_connection()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.provider_subject, "autofactum-merge-test[bot]");
        assert_eq!(first.repositories, ["annymsMthd/autofactum"]);
        assert_eq!(first.pem_sha256.len(), 32);
        assert_ne!(first.pem_sha256.as_slice(), first_key.as_bytes());
        assert_eq!(service.settings().await.unwrap().status, "ready");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&secret_path)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }

        let second_key = private_key();
        service
            .configure(configuration(second_key.clone()))
            .await
            .unwrap();
        let second = repository
            .load_github_merge_app_connection()
            .await
            .unwrap()
            .unwrap();
        assert_ne!(first.pem_sha256, second.pem_sha256);
        assert_eq!(std::fs::read_to_string(&secret_path).unwrap(), second_key);
        assert_eq!(token_calls.load(Ordering::SeqCst), 2);

        service.disconnect().await.unwrap();
        assert!(!secret_path.exists());
        assert_eq!(service.settings().await.unwrap().status, "not_configured");
        assert!(
            repository
                .load_github_merge_app_connection()
                .await
                .unwrap()
                .is_none()
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn guided_manifest_flow_is_replay_safe_and_never_exposes_private_key(pool: PgPool) {
        let (base_url, _) = mock_github().await;
        let directory = tempfile::tempdir().unwrap();
        let secret_path = directory.path().join("secrets/github-merge-app.pem");
        let repository = PgRunRepository::new(pool);
        let service = GithubMergeSetupService::new(repository.clone(), secret_path.clone())
            .unwrap()
            .with_base_urls(base_url.clone(), base_url);

        let start = service.begin("http://factory.local:8081").await.unwrap();
        assert!(start.manifest.contains("pull_requests"));
        assert!(!start.manifest.contains("PRIVATE KEY"));
        let state = reqwest::Url::parse(&start.action_url)
            .unwrap()
            .query_pairs()
            .find(|(name, _)| name == "state")
            .unwrap()
            .1
            .into_owned();
        std::fs::create_dir_all(secret_path.parent().unwrap()).unwrap();
        let stale = secret_path.with_extension("pending-stale-candidate");
        std::fs::write(&stale, "stale").unwrap();
        service
            .complete_manifest(&state, "test-code")
            .await
            .unwrap();
        assert!(!stale.exists());
        assert!(matches!(
            service
                .complete_manifest(&state, "test-code")
                .await
                .unwrap_err(),
            super::GithubMergeSetupError::InvalidSetupState
        ));
        assert_eq!(
            service.settings().await.unwrap().status,
            "installation_required"
        );
        service.verify_installation(789).await.unwrap();
        let settings = service.settings().await.unwrap();
        assert_eq!(settings.status, "repository_selection_required");
        assert_eq!(settings.available_repositories.len(), 2);
        service
            .set_repositories(vec!["annymsMthd/autofactum".into()])
            .await
            .unwrap();
        let settings = service.settings().await.unwrap();
        assert_eq!(settings.status, "ready");
        assert_eq!(settings.repositories, ["annymsMthd/autofactum"]);
        assert!(secret_path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&secret_path)
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
        let stored = repository
            .load_github_merge_app_connection()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.pem_sha256.len(), 32);
        assert_ne!(
            stored.pem_sha256.as_slice(),
            std::fs::read(&secret_path).unwrap()
        );
    }
}
