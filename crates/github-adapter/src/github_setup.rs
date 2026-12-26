use std::{
    collections::BTreeSet,
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

use autofactum_storage::{GithubAppConnectionRecord, PgRunRepository, StoreError};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::sync::Mutex;

use crate::{
    GithubAppConfig, GithubAppCredentialError, GithubAppCredentialProvider,
    GithubCredentialProvider, GithubOutputError, GithubToken,
    github_app::{sign_app_jwt, unix_timestamp},
};

const SETUP_STATE_LIFETIME_SECONDS: i32 = 10 * 60;

#[derive(Clone)]
pub struct GithubSetupService {
    repository: PgRunRepository,
    client: Client,
    secret_path: PathBuf,
    api_base_url: String,
    web_base_url: String,
}

impl GithubSetupService {
    pub fn new(
        repository: PgRunRepository,
        secret_path: PathBuf,
    ) -> Result<Self, GithubSetupError> {
        Ok(Self {
            repository,
            client: Client::builder()
                .user_agent("autofactum/0.1")
                .build()
                .map_err(|_| GithubSetupError::Http)?,
            secret_path,
            api_base_url: "https://api.github.com".into(),
            web_base_url: "https://github.com".into(),
        })
    }

    pub fn with_base_urls(mut self, api_base_url: String, web_base_url: String) -> Self {
        self.api_base_url = api_base_url;
        self.web_base_url = web_base_url;
        self
    }

    pub async fn begin(&self, origin: &str) -> Result<GithubManifestStart, GithubSetupError> {
        let origin = normalized_origin(origin)?;
        let mut state_bytes = [0_u8; 32];
        OsRng.fill_bytes(&mut state_bytes);
        let state = URL_SAFE_NO_PAD.encode(state_bytes);
        let state_sha256: [u8; 32] = Sha256::digest(state.as_bytes()).into();
        self.repository
            .create_github_setup_state(&state_sha256, &origin, SETUP_STATE_LIFETIME_SECONDS)
            .await?;

        let host = Url::parse(&origin)
            .map_err(|_| GithubSetupError::InvalidOrigin)?
            .host_str()
            .ok_or(GithubSetupError::InvalidOrigin)?
            .replace(['.', ':'], "-");
        let suffix = &state[..8];
        let manifest = json!({
            "name": format!("Autofactum {host} {suffix}"),
            "url": origin,
            "redirect_url": format!("{origin}/v1/github/setup/callback"),
            "setup_url": format!("{origin}/v1/github/setup/install"),
            "public": false,
            "default_permissions": {
                "checks": "read",
                "contents": "write",
                "issues": "write",
                "metadata": "read",
                "pull_requests": "write"
            },
            "default_events": []
        });

        Ok(GithubManifestStart {
            action_url: format!(
                "{}/settings/apps/new?state={}",
                self.web_base_url.trim_end_matches('/'),
                state
            ),
            manifest: serde_json::to_string(&manifest)?,
        })
    }

    pub async fn complete_manifest(
        &self,
        state: &str,
        code: &str,
    ) -> Result<GithubManifestCompletion, GithubSetupError> {
        if state.is_empty() || code.is_empty() {
            return Err(GithubSetupError::InvalidSetupState);
        }
        let state_sha256: [u8; 32] = Sha256::digest(state.as_bytes()).into();
        let origin = self
            .repository
            .consume_github_setup_state(&state_sha256)
            .await?
            .ok_or(GithubSetupError::InvalidSetupState)?;

        let response = self
            .client
            .post(format!(
                "{}/app-manifests/{code}/conversions",
                self.api_base_url.trim_end_matches('/')
            ))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .send()
            .await
            .map_err(|_| GithubSetupError::Http)?;
        if response.status() != StatusCode::CREATED {
            return Err(GithubSetupError::ManifestExchangeRejected(
                response.status(),
            ));
        }
        let converted = response
            .json::<ManifestConversion>()
            .await
            .map_err(|_| GithubSetupError::InvalidGithubResponse)?;
        if converted.id == 0 || converted.slug.is_empty() || converted.pem.is_empty() {
            return Err(GithubSetupError::InvalidGithubResponse);
        }

        write_secret_atomically(&self.secret_path, converted.pem.as_bytes())?;
        let pem_sha256: [u8; 32] = Sha256::digest(converted.pem.as_bytes()).into();
        self.repository
            .save_github_app_connection(
                i64::try_from(converted.id).map_err(|_| GithubSetupError::InvalidGithubResponse)?,
                &converted.slug,
                &pem_sha256,
            )
            .await?;

        Ok(GithubManifestCompletion {
            install_url: format!(
                "{}/apps/{}/installations/new",
                self.web_base_url.trim_end_matches('/'),
                converted.slug
            ),
            return_origin: origin,
        })
    }

    pub async fn verify_installation(&self, installation_id: u64) -> Result<(), GithubSetupError> {
        let connection = self
            .repository
            .load_github_app_connection()
            .await?
            .ok_or(GithubSetupError::NotConfigured)?;
        let private_key =
            std::fs::read(&self.secret_path).map_err(|_| GithubSetupError::SecretStorage)?;
        let app_id =
            u64::try_from(connection.app_id).map_err(|_| GithubSetupError::InvalidStoredConfig)?;
        let jwt = sign_app_jwt(app_id, &private_key, unix_timestamp()?)?;
        let response = self
            .client
            .get(format!(
                "{}/app/installations/{installation_id}",
                self.api_base_url.trim_end_matches('/')
            ))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .bearer_auth(jwt)
            .send()
            .await
            .map_err(|_| GithubSetupError::Http)?;
        if response.status() != StatusCode::OK {
            return Err(GithubSetupError::InstallationRejected(response.status()));
        }
        let installation = response
            .json::<InstallationResponse>()
            .await
            .map_err(|_| GithubSetupError::InvalidGithubResponse)?;
        if installation.id != installation_id || installation.app_id != app_id {
            return Err(GithubSetupError::InstallationMismatch);
        }
        self.repository
            .set_github_installation(
                i64::try_from(installation_id)
                    .map_err(|_| GithubSetupError::InvalidGithubResponse)?,
            )
            .await?;
        Ok(())
    }

    pub async fn available_repositories(&self) -> Result<Vec<String>, GithubSetupError> {
        let (connection, token) = self.management_token().await?;
        let response = self
            .client
            .get(format!(
                "{}/installation/repositories?per_page=100",
                self.api_base_url.trim_end_matches('/')
            ))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .bearer_auth(token)
            .send()
            .await
            .map_err(|_| GithubSetupError::Http)?;
        if response.status() != StatusCode::OK {
            return Err(GithubSetupError::RepositoryDiscoveryRejected(
                response.status(),
            ));
        }
        let repositories = response
            .json::<RepositoryList>()
            .await
            .map_err(|_| GithubSetupError::InvalidGithubResponse)?;
        if repositories.total_count > repositories.repositories.len() {
            return Err(GithubSetupError::TooManyRepositories);
        }
        let mut names = repositories
            .repositories
            .into_iter()
            .map(|repository| repository.full_name)
            .collect::<Vec<_>>();
        names.sort();
        names.dedup();
        if connection.installation_id.is_none() {
            return Err(GithubSetupError::InstallationRequired);
        }
        Ok(names)
    }

    pub async fn set_repositories(
        &self,
        repositories: Vec<String>,
    ) -> Result<(), GithubSetupError> {
        let selected = repositories.into_iter().collect::<BTreeSet<_>>();
        if selected.is_empty() {
            return Err(GithubSetupError::RepositorySelectionRequired);
        }
        let available = self
            .available_repositories()
            .await?
            .into_iter()
            .collect::<BTreeSet<_>>();
        if !selected.is_subset(&available) {
            return Err(GithubSetupError::RepositoryNotInstalled);
        }
        self.repository
            .set_github_repositories(&selected.into_iter().collect::<Vec<_>>())
            .await?;
        Ok(())
    }

    pub async fn local_settings(&self) -> Result<GithubConnectionSettings, GithubSetupError> {
        let Some(connection) = self.repository.load_github_app_connection().await? else {
            return Ok(GithubConnectionSettings {
                status: "not_configured",
                app_slug: None,
                installation_id: None,
                repositories: Vec::new(),
                available_repositories: Vec::new(),
            });
        };
        let status = if connection.installation_id.is_none() {
            "installation_required"
        } else if connection.repositories.is_empty() {
            "repository_selection_required"
        } else {
            "ready"
        };
        Ok(GithubConnectionSettings {
            status,
            app_slug: Some(connection.app_slug),
            installation_id: connection.installation_id,
            repositories: connection.repositories,
            available_repositories: Vec::new(),
        })
    }

    pub async fn settings(&self) -> Result<GithubConnectionSettings, GithubSetupError> {
        let mut settings = self.local_settings().await?;
        if settings.installation_id.is_some() {
            settings.available_repositories = self.available_repositories().await?;
        }
        Ok(settings)
    }

    pub async fn disconnect(&self) -> Result<Option<String>, GithubSetupError> {
        let connection = self.repository.load_github_app_connection().await?;
        self.repository.delete_github_app_connection().await?;
        if self.secret_path.exists() {
            std::fs::remove_file(&self.secret_path).map_err(|_| GithubSetupError::SecretStorage)?;
        }
        Ok(connection.map(|_| {
            format!(
                "{}/settings/installations",
                self.web_base_url.trim_end_matches('/')
            )
        }))
    }

    async fn management_token(
        &self,
    ) -> Result<(GithubAppConnectionRecord, String), GithubSetupError> {
        let connection = self
            .repository
            .load_github_app_connection()
            .await?
            .ok_or(GithubSetupError::NotConfigured)?;
        let installation_id = connection
            .installation_id
            .ok_or(GithubSetupError::InstallationRequired)?;
        let private_key =
            std::fs::read(&self.secret_path).map_err(|_| GithubSetupError::SecretStorage)?;
        let app_id =
            u64::try_from(connection.app_id).map_err(|_| GithubSetupError::InvalidStoredConfig)?;
        let jwt = sign_app_jwt(app_id, &private_key, unix_timestamp()?)?;
        let response = self
            .client
            .post(format!(
                "{}/app/installations/{installation_id}/access_tokens",
                self.api_base_url.trim_end_matches('/')
            ))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .bearer_auth(jwt)
            .json(&json!({
                "permissions": {
                    "contents": "write",
                    "issues": "write",
                    "metadata": "read",
                    "pull_requests": "write"
                }
            }))
            .send()
            .await
            .map_err(|_| GithubSetupError::Http)?;
        if response.status() != StatusCode::CREATED {
            return Err(GithubSetupError::TokenIssuanceRejected(response.status()));
        }
        let token = response
            .json::<ManagementTokenResponse>()
            .await
            .map_err(|_| GithubSetupError::InvalidGithubResponse)?;
        if token.token.is_empty() {
            return Err(GithubSetupError::InvalidGithubResponse);
        }
        Ok((connection, token.token))
    }
}

#[derive(Clone)]
pub struct StoredGithubCredentialProvider {
    repository: PgRunRepository,
    secret_path: PathBuf,
    api_base_url: String,
    cache: Arc<Mutex<Option<StoredProviderCache>>>,
}

impl StoredGithubCredentialProvider {
    pub fn new(repository: PgRunRepository, secret_path: PathBuf) -> Self {
        Self {
            repository,
            secret_path,
            api_base_url: "https://api.github.com".into(),
            cache: Arc::new(Mutex::new(None)),
        }
    }

    pub fn with_api_base_url(mut self, api_base_url: String) -> Self {
        self.api_base_url = api_base_url;
        self
    }

    pub async fn health(
        &self,
        target_repository: Option<&str>,
    ) -> Result<crate::GithubCredentialHealth, GithubOutputError> {
        let provider = self.provider().await?;
        // Without automation settings, report basic connection health.
        let repository = target_repository.unwrap_or_else(|| provider.first_repository());
        provider
            .health(repository)
            .await
            .map_err(|_| GithubOutputError::CredentialResolution)
    }

    async fn provider(&self) -> Result<GithubAppCredentialProvider, GithubOutputError> {
        let connection = self
            .repository
            .load_github_app_connection()
            .await
            .map_err(GithubOutputError::Storage)?
            .ok_or(GithubOutputError::CredentialResolution)?;
        let installation_id = connection
            .installation_id
            .ok_or(GithubOutputError::CredentialResolution)?;
        if connection.repositories.is_empty() {
            return Err(GithubOutputError::CredentialResolution);
        }

        let mut cache = self.cache.lock().await;
        if let Some(cached) = cache.as_ref()
            && cached.connection == connection
        {
            return Ok(cached.provider.clone());
        }
        let mut config = GithubAppConfig::new(
            u64::try_from(connection.app_id)
                .map_err(|_| GithubOutputError::CredentialResolution)?,
            u64::try_from(installation_id).map_err(|_| GithubOutputError::CredentialResolution)?,
            connection.repositories.clone(),
            self.secret_path.clone(),
        );
        config.api_base_url = self.api_base_url.clone();
        let provider = GithubAppCredentialProvider::new(config)
            .map_err(|_| GithubOutputError::CredentialResolution)?;
        *cache = Some(StoredProviderCache {
            connection,
            provider: provider.clone(),
        });
        Ok(provider)
    }
}

impl crate::GithubTargetPublicationCredential for StoredGithubCredentialProvider {}

impl GithubCredentialProvider for StoredGithubCredentialProvider {
    async fn resolve(&self, repository: &str) -> Result<GithubToken, GithubOutputError> {
        self.provider().await?.resolve(repository).await
    }
}

struct StoredProviderCache {
    connection: GithubAppConnectionRecord,
    provider: GithubAppCredentialProvider,
}

#[derive(Debug, Serialize)]
pub struct GithubManifestStart {
    pub action_url: String,
    pub manifest: String,
}

#[derive(Debug, Serialize)]
pub struct GithubManifestCompletion {
    pub install_url: String,
    pub return_origin: String,
}

#[derive(Debug, Serialize)]
pub struct GithubConnectionSettings {
    pub status: &'static str,
    pub app_slug: Option<String>,
    pub installation_id: Option<i64>,
    pub repositories: Vec<String>,
    pub available_repositories: Vec<String>,
}

#[derive(Debug, Error)]
pub enum GithubSetupError {
    #[error("GitHub setup origin is invalid")]
    InvalidOrigin,
    #[error("GitHub setup state is invalid, expired, or already used")]
    InvalidSetupState,
    #[error("GitHub App is not configured")]
    NotConfigured,
    #[error("GitHub App installation is required")]
    InstallationRequired,
    #[error("at least one repository must be selected")]
    RepositorySelectionRequired,
    #[error("selected repository is not available to the installation")]
    RepositoryNotInstalled,
    #[error("GitHub App secret storage failed")]
    SecretStorage,
    #[error("stored GitHub App configuration is invalid")]
    InvalidStoredConfig,
    #[error("GitHub App installation did not match the configured App")]
    InstallationMismatch,
    #[error(
        "GitHub installation has more than 100 repositories; narrow the installation selection"
    )]
    TooManyRepositories,
    #[error("GitHub manifest exchange was rejected with status {0}")]
    ManifestExchangeRejected(StatusCode),
    #[error("GitHub installation verification was rejected with status {0}")]
    InstallationRejected(StatusCode),
    #[error("GitHub token issuance was rejected with status {0}")]
    TokenIssuanceRejected(StatusCode),
    #[error("GitHub token permissions do not match the credential role")]
    UnexpectedTokenPermissions,
    #[error("GitHub repository discovery was rejected with status {0}")]
    RepositoryDiscoveryRejected(StatusCode),
    #[error("GitHub returned an invalid setup response")]
    InvalidGithubResponse,
    #[error("GitHub setup request failed")]
    Http,
    #[error(transparent)]
    Storage(#[from] StoreError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Credential(#[from] GithubAppCredentialError),
}

#[derive(Debug, Deserialize)]
struct ManifestConversion {
    id: u64,
    slug: String,
    pem: String,
}

#[derive(Debug, Deserialize)]
struct InstallationResponse {
    id: u64,
    app_id: u64,
}

#[derive(Debug, Deserialize)]
struct ManagementTokenResponse {
    token: String,
}

#[derive(Debug, Deserialize)]
struct RepositoryList {
    total_count: usize,
    repositories: Vec<RepositorySummary>,
}

#[derive(Debug, Deserialize)]
struct RepositorySummary {
    full_name: String,
}

fn normalized_origin(origin: &str) -> Result<String, GithubSetupError> {
    let parsed = Url::parse(origin).map_err(|_| GithubSetupError::InvalidOrigin)?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || parsed.username() != ""
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed.path() != "/"
    {
        return Err(GithubSetupError::InvalidOrigin);
    }
    Ok(origin.trim_end_matches('/').to_owned())
}

fn write_secret_atomically(path: &Path, secret: &[u8]) -> Result<(), GithubSetupError> {
    let parent = path.parent().ok_or(GithubSetupError::SecretStorage)?;
    std::fs::create_dir_all(parent).map_err(|_| GithubSetupError::SecretStorage)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| GithubSetupError::SecretStorage)?;
    }
    let temporary = parent.join(format!(
        ".github-app-{}.tmp",
        URL_SAFE_NO_PAD.encode(random_bytes())
    ));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = options
        .open(&temporary)
        .map_err(|_| GithubSetupError::SecretStorage)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|_| GithubSetupError::SecretStorage)?;
    }
    file.write_all(secret)
        .and_then(|()| file.sync_all())
        .map_err(|_| GithubSetupError::SecretStorage)?;
    std::fs::rename(&temporary, path).map_err(|_| GithubSetupError::SecretStorage)?;
    Ok(())
}

fn random_bytes() -> [u8; 16] {
    let mut bytes = [0_u8; 16];
    OsRng.fill_bytes(&mut bytes);
    bytes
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

    use super::{GithubSetupError, GithubSetupService, StoredGithubCredentialProvider};
    use crate::GithubCredentialProvider;
    use autofactum_storage::PgRunRepository;

    #[derive(Clone)]
    struct MockGithub {
        pem: Arc<String>,
        token_calls: Arc<AtomicUsize>,
    }

    async fn convert_manifest(State(state): State<MockGithub>) -> (StatusCode, Json<Value>) {
        (
            StatusCode::CREATED,
            Json(json!({
                "id": 123,
                "slug": "autofactum-test",
                "pem": state.pem.as_str()
            })),
        )
    }

    async fn installation(headers: HeaderMap) -> Json<Value> {
        assert_bearer_jwt(&headers);
        Json(json!({"id": 789, "app_id": 123}))
    }

    async fn token(
        State(state): State<MockGithub>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        assert_bearer_jwt(&headers);
        state.token_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(repositories) = body.get("repositories") {
            assert_eq!(repositories, &json!(["autofactum"]));
        }
        (
            StatusCode::CREATED,
            Json(json!({
                "token": "ephemeral-installation-token",
                "expires_at": "2099-01-01T00:00:00Z",
                "permissions": {
                    "contents": "write",
                    "issues": "write",
                    "metadata": "read",
                    "pull_requests": "write"
                }
            })),
        )
    }

    async fn repositories(headers: HeaderMap) -> Json<Value> {
        let authorization = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap();
        assert_eq!(authorization, "Bearer ephemeral-installation-token");
        Json(json!({
            "total_count": 2,
            "repositories": [
                {"full_name": "annymsMthd/autofactum"},
                {"full_name": "annymsMthd/another"}
            ]
        }))
    }

    fn assert_bearer_jwt(headers: &HeaderMap) {
        let authorization = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap();
        let jwt = authorization.strip_prefix("Bearer ").unwrap();
        assert_eq!(jwt.split('.').count(), 3);
    }

    async fn mock_github() -> (String, Arc<AtomicUsize>) {
        let pem = RsaPrivateKey::new(&mut thread_rng(), 2048)
            .unwrap()
            .to_pkcs8_pem(LineEnding::LF)
            .unwrap()
            .to_string();
        let token_calls = Arc::new(AtomicUsize::new(0));
        let state = MockGithub {
            pem: Arc::new(pem),
            token_calls: token_calls.clone(),
        };
        let app = Router::new()
            .route(
                "/app-manifests/test-code/conversions",
                post(convert_manifest),
            )
            .route("/app/installations/789", get(installation))
            .route("/app/installations/789/access_tokens", post(token))
            .route("/installation/repositories", get(repositories))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}"), token_calls)
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn manifest_install_repository_and_disconnect_flow_is_restart_safe(pool: PgPool) {
        let (base_url, token_calls) = mock_github().await;
        let directory = tempfile::tempdir().unwrap();
        let secret_path = directory.path().join("secrets/github-app.pem");
        let repository = PgRunRepository::new(pool);
        let service = GithubSetupService::new(repository.clone(), secret_path.clone())
            .unwrap()
            .with_base_urls(base_url.clone(), base_url.clone());

        let start = service.begin("http://factory.local:8081").await.unwrap();
        let state = reqwest::Url::parse(&start.action_url)
            .unwrap()
            .query_pairs()
            .find(|(name, _)| name == "state")
            .unwrap()
            .1
            .into_owned();
        assert!(!start.manifest.contains("PRIVATE KEY"));

        let completion = service
            .complete_manifest(&state, "test-code")
            .await
            .unwrap();
        assert!(
            completion
                .install_url
                .ends_with("/apps/autofactum-test/installations/new")
        );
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
        let replay = service
            .complete_manifest(&state, "test-code")
            .await
            .unwrap_err();
        assert!(matches!(replay, GithubSetupError::InvalidSetupState));

        service.verify_installation(789).await.unwrap();
        let settings = service.settings().await.unwrap();
        assert_eq!(settings.status, "repository_selection_required");
        assert_eq!(settings.available_repositories.len(), 2);

        service
            .set_repositories(vec!["annymsMthd/autofactum".into()])
            .await
            .unwrap();
        let stored = repository
            .load_github_app_connection()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.repositories, ["annymsMthd/autofactum"]);
        assert_eq!(stored.pem_sha256.len(), 32);

        let provider = StoredGithubCredentialProvider::new(repository, secret_path.clone())
            .with_api_base_url(base_url);
        provider.resolve("annymsMthd/autofactum").await.unwrap();
        provider.resolve("annymsMthd/autofactum").await.unwrap();
        assert!(token_calls.load(Ordering::SeqCst) >= 3);
        assert!(provider.resolve("someone/else").await.is_err());

        service.disconnect().await.unwrap();
        assert!(!secret_path.exists());
        assert_eq!(
            service.local_settings().await.unwrap().status,
            "not_configured"
        );
    }
}
