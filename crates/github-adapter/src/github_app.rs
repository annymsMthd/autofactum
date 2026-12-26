use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use tokio::sync::Mutex;

use crate::{GithubCredentialProvider, GithubOutputError, GithubToken};

const TOKEN_REFRESH_MARGIN_SECONDS: i64 = 60;
const JWT_LIFETIME_SECONDS: i64 = 9 * 60;

#[derive(Debug, Clone)]
pub struct GithubAppConfig {
    pub app_id: u64,
    pub installation_id: u64,
    pub repositories: BTreeSet<String>,
    pub private_key_path: PathBuf,
    pub private_key_sha256: Option<[u8; 32]>,
    pub api_base_url: String,
    pub requested_permissions: Option<BTreeMap<String, String>>,
    pub require_exact_permissions: bool,
}

impl GithubAppConfig {
    pub fn new(
        app_id: u64,
        installation_id: u64,
        repositories: impl IntoIterator<Item = String>,
        private_key_path: PathBuf,
    ) -> Self {
        Self {
            app_id,
            installation_id,
            repositories: repositories.into_iter().collect(),
            private_key_path,
            private_key_sha256: None,
            api_base_url: "https://api.github.com".into(),
            requested_permissions: None,
            require_exact_permissions: false,
        }
    }

    #[must_use]
    pub fn with_permissions(mut self, permissions: BTreeMap<String, String>) -> Self {
        self.requested_permissions = Some(permissions);
        self
    }

    #[must_use]
    pub fn requiring_exact_permissions(mut self) -> Self {
        self.require_exact_permissions = true;
        self
    }

    #[must_use]
    pub fn requiring_private_key_sha256(mut self, digest: [u8; 32]) -> Self {
        self.private_key_sha256 = Some(digest);
        self
    }

    fn validate(&self) -> Result<(), GithubAppCredentialError> {
        if self.app_id == 0 {
            return Err(GithubAppCredentialError::InvalidConfiguration(
                "GitHub App ID must be non-zero",
            ));
        }
        if self.installation_id == 0 {
            return Err(GithubAppCredentialError::InvalidConfiguration(
                "GitHub installation ID must be non-zero",
            ));
        }
        if self.repositories.is_empty() {
            return Err(GithubAppCredentialError::InvalidConfiguration(
                "at least one repository must be allowed",
            ));
        }
        if self.repositories.iter().any(|repository| {
            let mut parts = repository.split('/');
            let owner = parts.next().unwrap_or_default();
            let name = parts.next().unwrap_or_default();
            owner.is_empty() || name.is_empty() || parts.next().is_some()
        }) {
            return Err(GithubAppCredentialError::InvalidConfiguration(
                "repositories must use owner/name form",
            ));
        }
        if !self.api_base_url.starts_with("http://") && !self.api_base_url.starts_with("https://") {
            return Err(GithubAppCredentialError::InvalidConfiguration(
                "GitHub API base URL must be HTTP(S)",
            ));
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct GithubAppCredentialProvider {
    config: Arc<GithubAppConfig>,
    client: Client,
    cache: Arc<Mutex<BTreeMap<String, CachedToken>>>,
}

impl std::fmt::Debug for GithubAppCredentialProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GithubAppCredentialProvider")
            .field("app_id", &self.config.app_id)
            .field("installation_id", &self.config.installation_id)
            .field("repositories", &self.config.repositories)
            .field("private_key_path", &self.config.private_key_path)
            .finish_non_exhaustive()
    }
}

impl GithubAppCredentialProvider {
    pub fn new(config: GithubAppConfig) -> Result<Self, GithubAppCredentialError> {
        config.validate()?;
        let client = Client::builder()
            .user_agent("autofactum/0.1")
            .build()
            .map_err(|_| GithubAppCredentialError::Http)?;
        Ok(Self {
            config: Arc::new(config),
            client,
            cache: Arc::new(Mutex::new(BTreeMap::new())),
        })
    }

    pub async fn resolve_app_token(
        &self,
        repository: &str,
    ) -> Result<GithubToken, GithubAppCredentialError> {
        if !self.config.repositories.contains(repository) {
            return Err(GithubAppCredentialError::RepositoryNotAllowed);
        }

        let now = unix_timestamp()?;
        if self.config.require_exact_permissions {
            self.verify_installation_grant(now).await?;
        }
        let mut cache = self.cache.lock().await;
        if let Some(cached) = cache.get(repository)
            && cached.expires_at - TOKEN_REFRESH_MARGIN_SECONDS > now
        {
            return Ok(GithubToken::new(cached.value.clone()));
        }

        let token = self.issue_token(repository, now).await?;
        let result = GithubToken::new(token.value.clone());
        cache.insert(repository.to_owned(), token);
        Ok(result)
    }

    pub async fn health(
        &self,
        repository: &str,
    ) -> Result<GithubCredentialHealth, GithubAppCredentialError> {
        self.resolve_app_token(repository).await?;
        let cache = self.cache.lock().await;
        let token = cache
            .get(repository)
            .ok_or(GithubAppCredentialError::InvalidResponse)?;
        Ok(GithubCredentialHealth {
            status: "ready",
            expires_at_unix: token.expires_at,
        })
    }

    pub fn first_repository(&self) -> &str {
        self.config
            .repositories
            .first()
            .expect("validated GitHub App configuration has a repository")
    }

    fn private_key(&self) -> Result<Vec<u8>, GithubAppCredentialError> {
        let private_key = std::fs::read(&self.config.private_key_path)
            .map_err(|_| GithubAppCredentialError::PrivateKey)?;
        if let Some(expected) = self.config.private_key_sha256 {
            let actual: [u8; 32] = Sha256::digest(&private_key).into();
            if actual != expected {
                return Err(GithubAppCredentialError::PrivateKey);
            }
        }
        Ok(private_key)
    }

    async fn verify_installation_grant(&self, now: i64) -> Result<(), GithubAppCredentialError> {
        let private_key = self.private_key()?;
        let jwt = sign_app_jwt(self.config.app_id, &private_key, now)?;
        let response = self
            .client
            .get(format!(
                "{}/app/installations/{}",
                self.config.api_base_url.trim_end_matches('/'),
                self.config.installation_id
            ))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .bearer_auth(jwt)
            .send()
            .await
            .map_err(|_| GithubAppCredentialError::Http)?;
        if response.status() != StatusCode::OK {
            return Err(GithubAppCredentialError::InstallationRejected(
                response.status(),
            ));
        }
        let installation = response
            .json::<InstallationGrantResponse>()
            .await
            .map_err(|_| GithubAppCredentialError::InvalidResponse)?;
        if installation.id != self.config.installation_id
            || installation.app_id != self.config.app_id
        {
            return Err(GithubAppCredentialError::InvalidResponse);
        }
        validate_permissions(
            &installation.permissions,
            self.config
                .requested_permissions
                .as_ref()
                .unwrap_or(&required_permissions()),
            true,
        )
    }

    async fn issue_token(
        &self,
        repository: &str,
        now: i64,
    ) -> Result<CachedToken, GithubAppCredentialError> {
        let private_key = self.private_key()?;
        let jwt = sign_app_jwt(self.config.app_id, &private_key, now)?;

        let repository_name = repository
            .split_once('/')
            .map(|(_, name)| name)
            .ok_or(GithubAppCredentialError::RepositoryNotAllowed)?;
        let response = self
            .client
            .post(format!(
                "{}/app/installations/{}/access_tokens",
                self.config.api_base_url.trim_end_matches('/'),
                self.config.installation_id
            ))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .bearer_auth(jwt)
            .json(&InstallationTokenRequest {
                repositories: [repository_name],
                permissions: self.config.requested_permissions.as_ref(),
            })
            .send()
            .await
            .map_err(|_| GithubAppCredentialError::Http)?;

        if response.status() != StatusCode::CREATED {
            return Err(GithubAppCredentialError::IssuanceRejected(
                response.status(),
            ));
        }
        let issued = response
            .json::<InstallationTokenResponse>()
            .await
            .map_err(|_| GithubAppCredentialError::InvalidResponse)?;
        validate_permissions(
            &issued.permissions,
            self.config
                .requested_permissions
                .as_ref()
                .unwrap_or(&required_permissions()),
            self.config.require_exact_permissions,
        )?;
        let expires_at = OffsetDateTime::parse(&issued.expires_at, &Rfc3339)
            .map_err(|_| GithubAppCredentialError::InvalidResponse)?
            .unix_timestamp();
        if issued.token.is_empty() || expires_at - TOKEN_REFRESH_MARGIN_SECONDS <= now {
            return Err(GithubAppCredentialError::InvalidResponse);
        }

        Ok(CachedToken {
            value: issued.token,
            expires_at,
        })
    }
}

impl GithubCredentialProvider for GithubAppCredentialProvider {
    async fn resolve(&self, repository: &str) -> Result<GithubToken, GithubOutputError> {
        self.resolve_app_token(repository)
            .await
            .map_err(|_| GithubOutputError::CredentialResolution)
    }
}

struct CachedToken {
    value: String,
    expires_at: i64,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct GithubCredentialHealth {
    pub status: &'static str,
    pub expires_at_unix: i64,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum GithubAppCredentialError {
    #[error("invalid GitHub App configuration: {0}")]
    InvalidConfiguration(&'static str),
    #[error("repository is not allowed for this GitHub App credential")]
    RepositoryNotAllowed,
    #[error("GitHub App private key is unavailable or invalid")]
    PrivateKey,
    #[error("GitHub App JWT signing failed")]
    Jwt,
    #[error("GitHub App credential request failed")]
    Http,
    #[error("GitHub rejected installation grant inspection with status {0}")]
    InstallationRejected(StatusCode),
    #[error("GitHub rejected installation-token issuance with status {0}")]
    IssuanceRejected(StatusCode),
    #[error("GitHub installation-token response was invalid")]
    InvalidResponse,
    #[error("GitHub installation token has insufficient permissions")]
    InsufficientPermissions,
    #[error("GitHub installation token has permissions outside its credential role")]
    UnexpectedPermissions,
    #[error("system clock is before the Unix epoch")]
    SystemClock,
}

#[derive(Serialize)]
struct AppClaims {
    iat: i64,
    exp: i64,
    iss: String,
}

#[derive(Serialize)]
struct InstallationTokenRequest<'a> {
    repositories: [&'a str; 1],
    #[serde(skip_serializing_if = "Option::is_none")]
    permissions: Option<&'a BTreeMap<String, String>>,
}

#[derive(Deserialize)]
struct InstallationGrantResponse {
    id: u64,
    app_id: u64,
    #[serde(default)]
    permissions: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct InstallationTokenResponse {
    token: String,
    expires_at: String,
    #[serde(default)]
    permissions: BTreeMap<String, String>,
}

fn required_permissions() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("contents".into(), "write".into()),
        ("issues".into(), "write".into()),
        ("metadata".into(), "read".into()),
        ("pull_requests".into(), "write".into()),
    ])
}

fn validate_permissions(
    actual: &BTreeMap<String, String>,
    required_permissions: &BTreeMap<String, String>,
    exact: bool,
) -> Result<(), GithubAppCredentialError> {
    if exact && actual != required_permissions {
        return Err(GithubAppCredentialError::UnexpectedPermissions);
    }
    for (permission, required) in required_permissions {
        let actual = actual.get(permission).map(String::as_str).unwrap_or("none");
        let sufficient = matches!(
            (required.as_str(), actual),
            ("read", "read" | "write") | ("write", "write")
        );
        if !sufficient {
            return Err(GithubAppCredentialError::InsufficientPermissions);
        }
    }
    Ok(())
}

pub(crate) fn sign_app_jwt(
    app_id: u64,
    private_key: &[u8],
    now: i64,
) -> Result<String, GithubAppCredentialError> {
    let key =
        EncodingKey::from_rsa_pem(private_key).map_err(|_| GithubAppCredentialError::PrivateKey)?;
    let claims = AppClaims {
        iat: now - 60,
        exp: now + JWT_LIFETIME_SECONDS,
        iss: app_id.to_string(),
    };
    encode(&Header::new(Algorithm::RS256), &claims, &key).map_err(|_| GithubAppCredentialError::Jwt)
}

pub(crate) fn unix_timestamp() -> Result<i64, GithubAppCredentialError> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| GithubAppCredentialError::SystemClock)?
        .as_secs();
    i64::try_from(seconds).map_err(|_| GithubAppCredentialError::SystemClock)
}

#[cfg(test)]
mod tests {
    use std::{
        collections::{BTreeMap, BTreeSet},
        sync::{
            Arc, OnceLock,
            atomic::{AtomicUsize, Ordering},
        },
    };

    use axum::{
        Json, Router,
        extract::State,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use rand::thread_rng;
    use rsa::{
        RsaPrivateKey,
        pkcs8::{EncodePrivateKey, LineEnding},
    };
    use serde_json::{Value, json};
    use tempfile::TempDir;

    use super::{GithubAppConfig, GithubAppCredentialError, GithubAppCredentialProvider};

    #[derive(Clone)]
    struct MockState {
        calls: Arc<AtomicUsize>,
        permissions: BTreeMap<String, String>,
    }

    async fn issue_token(
        State(state): State<MockState>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        state.calls.fetch_add(1, Ordering::SeqCst);
        let authorization = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .expect("authorization header");
        let jwt = authorization
            .strip_prefix("Bearer ")
            .expect("bearer authorization");
        assert_eq!(jwt.split('.').count(), 3);
        assert_eq!(body["repositories"], json!(["autofactum"]));
        assert!(body.get("permissions").is_none());

        (
            StatusCode::CREATED,
            Json(json!({
                "token": "installation-secret-never-display",
                "expires_at": "2099-01-01T00:00:00Z",
                "permissions": state.permissions,
            })),
        )
    }

    async fn mock_provider(
        permissions: BTreeMap<String, String>,
    ) -> (GithubAppCredentialProvider, Arc<AtomicUsize>, TempDir) {
        let calls = Arc::new(AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = Router::new()
            .route("/app/installations/456/access_tokens", post(issue_token))
            .with_state(MockState {
                calls: calls.clone(),
                permissions,
            });
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let key_directory = tempfile::tempdir().unwrap();
        let key_path = key_directory.path().join("github-app-test-key.pem");
        std::fs::write(&key_path, generated_test_key()).unwrap();
        let mut config = GithubAppConfig::new(
            123,
            456,
            BTreeSet::from(["annymsMthd/autofactum".into()]),
            key_path,
        );
        config.api_base_url = format!("http://{address}");
        (
            GithubAppCredentialProvider::new(config).unwrap(),
            calls,
            key_directory,
        )
    }

    fn generated_test_key() -> &'static str {
        static KEY: OnceLock<String> = OnceLock::new();
        KEY.get_or_init(|| {
            RsaPrivateKey::new(&mut thread_rng(), 2048)
                .unwrap()
                .to_pkcs8_pem(LineEnding::LF)
                .unwrap()
                .to_string()
        })
    }

    fn full_permissions() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("checks".into(), "read".into()),
            ("contents".into(), "write".into()),
            ("issues".into(), "write".into()),
            ("metadata".into(), "read".into()),
            ("pull_requests".into(), "write".into()),
        ])
    }

    #[tokio::test]
    async fn issues_scoped_token_caches_refreshes_and_redacts() {
        let (provider, calls, _key_directory) = mock_provider(full_permissions()).await;

        let token = provider
            .resolve_app_token("annymsMthd/autofactum")
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(format!("{token:?}"), "GithubToken([REDACTED])");

        provider
            .resolve_app_token("annymsMthd/autofactum")
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        provider
            .cache
            .lock()
            .await
            .get_mut("annymsMthd/autofactum")
            .unwrap()
            .expires_at = 0;
        provider
            .resolve_app_token("annymsMthd/autofactum")
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let audit = format!("{provider:?}");
        assert!(!audit.contains("installation-secret-never-display"));
    }

    #[tokio::test]
    async fn rejects_repository_outside_allowlist_without_issuing() {
        let (provider, calls, _key_directory) = mock_provider(full_permissions()).await;
        let error = provider
            .resolve_app_token("someone/else")
            .await
            .unwrap_err();
        assert_eq!(error, GithubAppCredentialError::RepositoryNotAllowed);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn rejects_token_with_insufficient_permissions() {
        let mut permissions = full_permissions();
        permissions.insert("contents".into(), "read".into());
        let (provider, calls, _key_directory) = mock_provider(permissions).await;
        let error = provider
            .resolve_app_token("annymsMthd/autofactum")
            .await
            .unwrap_err();
        assert_eq!(error, GithubAppCredentialError::InsufficientPermissions);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
