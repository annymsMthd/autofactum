use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
};

use autofactum_storage::{GithubAppRole, GithubWorkflowSourceAppConnectionRecord, PgRunRepository};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::{RngCore, rngs::OsRng};
use reqwest::{Client, StatusCode, Url};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::{
    GithubConnectionSettings, GithubManifestCompletion, GithubManifestStart, GithubSetupError,
    github_app::{sign_app_jwt, unix_timestamp},
};

const SETUP_STATE_LIFETIME_SECONDS: i32 = 10 * 60;
const WORKFLOW_SOURCE_ROLE: GithubAppRole = GithubAppRole::WorkflowSource;

pub(crate) fn workflow_source_secret_path(base: &Path, digest: &[u8; 32]) -> PathBuf {
    let suffix = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let file_name = base
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("github-workflow-source-app.pem");
    base.with_file_name(format!("{file_name}.{suffix}"))
}

fn read_selected_workflow_source_secret(
    base: &Path,
    connection: &GithubWorkflowSourceAppConnectionRecord,
) -> Result<Vec<u8>, GithubSetupError> {
    let selected = workflow_source_secret_path(base, &connection.pem_sha256);
    let key = std::fs::read(selected).map_err(|_| GithubSetupError::SecretStorage)?;
    let fingerprint: [u8; 32] = Sha256::digest(&key).into();
    if fingerprint != connection.pem_sha256 {
        return Err(GithubSetupError::InvalidStoredConfig);
    }
    Ok(key)
}

#[derive(Clone)]
pub struct GithubWorkflowSourceSetupService {
    repository: PgRunRepository,
    client: Client,
    secret_path: PathBuf,
    api_base_url: String,
    web_base_url: String,
}

impl GithubWorkflowSourceSetupService {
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
            .create_github_workflow_source_setup_state(
                &state_sha256,
                &origin,
                WORKFLOW_SOURCE_ROLE,
                SETUP_STATE_LIFETIME_SECONDS,
            )
            .await?;

        let host = Url::parse(&origin)
            .map_err(|_| GithubSetupError::InvalidOrigin)?
            .host_str()
            .ok_or(GithubSetupError::InvalidOrigin)?
            .replace(['.', ':'], "-");
        let suffix = &state[..8];
        let manifest = json!({
            "name": format!("Autofactum source {host} {suffix}"),
            "url": origin,
            "redirect_url": format!("{origin}/v1/github/workflow-source/setup/callback"),
            "setup_url": format!("{origin}/v1/github/workflow-source/setup/install"),
            "public": false,
            "default_permissions": {
                "contents": "read",
                "metadata": "read"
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
            .consume_github_workflow_source_setup_state(&state_sha256, WORKFLOW_SOURCE_ROLE)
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

        let pem_sha256: [u8; 32] = Sha256::digest(converted.pem.as_bytes()).into();
        let candidate_secret_path = workflow_source_secret_path(&self.secret_path, &pem_sha256);
        write_secret_atomically(&candidate_secret_path, converted.pem.as_bytes())?;
        let connection = GithubWorkflowSourceAppConnectionRecord {
            app_id: i64::try_from(converted.id)
                .map_err(|_| GithubSetupError::InvalidGithubResponse)?,
            app_slug: converted.slug.clone(),
            installation_id: None,
            repositories: Vec::new(),
            pem_sha256,
        };
        if let Err(error) = self
            .repository
            .save_github_workflow_source_app_connection(&connection)
            .await
        {
            // The content-addressed candidate may already be selected by the
            // current connection or a concurrent successful callback. Leaving
            // an unreferenced candidate is safe; deleting a referenced one is not.
            return Err(error.into());
        }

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
            .load_github_workflow_source_app_connection()
            .await?
            .ok_or(GithubSetupError::NotConfigured)?;
        self.validate_installation_grant(&connection, installation_id)
            .await?;
        self.repository
            .set_github_workflow_source_installation(
                connection.app_id,
                &connection.pem_sha256,
                i64::try_from(installation_id)
                    .map_err(|_| GithubSetupError::InvalidGithubResponse)?,
            )
            .await?;
        Ok(())
    }

    async fn validate_installation_grant(
        &self,
        connection: &GithubWorkflowSourceAppConnectionRecord,
        installation_id: u64,
    ) -> Result<(), GithubSetupError> {
        let private_key = read_selected_workflow_source_secret(&self.secret_path, connection)?;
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
        let expected_permissions = BTreeMap::from([
            ("contents".to_owned(), "read".to_owned()),
            ("metadata".to_owned(), "read".to_owned()),
        ]);
        if installation.permissions != expected_permissions {
            return Err(GithubSetupError::UnexpectedTokenPermissions);
        }
        Ok(())
    }

    pub async fn available_repositories(&self) -> Result<Vec<String>, GithubSetupError> {
        let connection = self
            .repository
            .load_github_workflow_source_app_connection()
            .await?
            .ok_or(GithubSetupError::NotConfigured)?;
        self.available_repositories_for(&connection).await
    }

    async fn available_repositories_for(
        &self,
        connection: &GithubWorkflowSourceAppConnectionRecord,
    ) -> Result<Vec<String>, GithubSetupError> {
        let installation_id = connection
            .installation_id
            .ok_or(GithubSetupError::InstallationRequired)?;
        self.validate_installation_grant(
            connection,
            u64::try_from(installation_id).map_err(|_| GithubSetupError::InvalidStoredConfig)?,
        )
        .await?;
        let token = self.management_token_for(connection).await?;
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
        let connection = self
            .repository
            .load_github_workflow_source_app_connection()
            .await?
            .ok_or(GithubSetupError::NotConfigured)?;
        let available = self
            .available_repositories_for(&connection)
            .await?
            .into_iter()
            .collect::<BTreeSet<_>>();
        if !selected.is_subset(&available) {
            return Err(GithubSetupError::RepositoryNotInstalled);
        }
        self.repository
            .set_github_workflow_source_repositories(
                connection.app_id,
                &connection.pem_sha256,
                connection
                    .installation_id
                    .ok_or(GithubSetupError::InstallationRequired)?,
                &selected.into_iter().collect::<Vec<_>>(),
            )
            .await?;
        Ok(())
    }

    pub async fn local_settings(&self) -> Result<GithubConnectionSettings, GithubSetupError> {
        let Some(connection) = self
            .repository
            .load_github_workflow_source_app_connection()
            .await?
        else {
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

    pub async fn selected_secret_is_valid(&self) -> Result<bool, GithubSetupError> {
        let Some(connection) = self
            .repository
            .load_github_workflow_source_app_connection()
            .await?
        else {
            return Ok(true);
        };
        Ok(read_selected_workflow_source_secret(&self.secret_path, &connection).is_ok())
    }

    pub async fn settings(&self) -> Result<GithubConnectionSettings, GithubSetupError> {
        let mut settings = self.local_settings().await?;
        if settings.installation_id.is_some() {
            settings.available_repositories = self.available_repositories().await?;
        }
        Ok(settings)
    }

    pub async fn disconnect(&self) -> Result<Option<String>, GithubSetupError> {
        let connection = self
            .repository
            .load_github_workflow_source_app_connection()
            .await?;
        self.repository
            .delete_github_workflow_source_app_connection()
            .await?;
        if let Some(connection) = &connection {
            let selected = workflow_source_secret_path(&self.secret_path, &connection.pem_sha256);
            if selected.exists() {
                std::fs::remove_file(selected).map_err(|_| GithubSetupError::SecretStorage)?;
            }
        }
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

    async fn management_token_for(
        &self,
        connection: &GithubWorkflowSourceAppConnectionRecord,
    ) -> Result<String, GithubSetupError> {
        let installation_id = connection
            .installation_id
            .ok_or(GithubSetupError::InstallationRequired)?;
        let private_key = read_selected_workflow_source_secret(&self.secret_path, connection)?;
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
                    "contents": "read",
                    "metadata": "read"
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
        let expected = BTreeMap::from([
            ("contents".to_owned(), "read".to_owned()),
            ("metadata".to_owned(), "read".to_owned()),
        ]);
        if token.token.is_empty() || token.permissions != expected {
            return Err(GithubSetupError::UnexpectedTokenPermissions);
        }
        Ok(token.token)
    }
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
    #[serde(default)]
    permissions: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct ManagementTokenResponse {
    token: String,
    permissions: BTreeMap<String, String>,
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
        ".github-workflow-source-app-{}.tmp",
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
    std::fs::File::open(parent)
        .and_then(|directory| directory.sync_all())
        .map_err(|_| GithubSetupError::SecretStorage)?;
    Ok(())
}

fn random_bytes() -> [u8; 16] {
    let mut bytes = [0_u8; 16];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, sync::Arc};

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
    use tokio::sync::RwLock;

    use super::{
        GithubWorkflowSourceSetupService, workflow_source_secret_path, write_secret_atomically,
    };
    use crate::GithubSetupError;
    use autofactum_storage::{GithubWorkflowSourceAppConnectionRecord, PgRunRepository};

    #[derive(Clone)]
    struct MockGithub {
        pem: Arc<String>,
        permissions: Arc<RwLock<BTreeMap<String, String>>>,
    }

    async fn convert_manifest(State(state): State<MockGithub>) -> (StatusCode, Json<Value>) {
        (
            StatusCode::CREATED,
            Json(json!({
                "id": 123,
                "slug": "autofactum-source-test",
                "pem": state.pem.as_str()
            })),
        )
    }

    async fn installation(State(state): State<MockGithub>, headers: HeaderMap) -> Json<Value> {
        assert_bearer_jwt(&headers);
        Json(json!({
            "id": 789,
            "app_id": 123,
            "permissions": state.permissions.read().await.clone()
        }))
    }

    async fn token(headers: HeaderMap, Json(body): Json<Value>) -> (StatusCode, Json<Value>) {
        assert_bearer_jwt(&headers);
        assert_eq!(
            body,
            json!({"permissions": {"contents": "read", "metadata": "read"}})
        );
        (
            StatusCode::CREATED,
            Json(json!({
                "token": "read-only-installation-token",
                "permissions": {"contents": "read", "metadata": "read"}
            })),
        )
    }

    async fn repositories(headers: HeaderMap) -> Json<Value> {
        assert_eq!(
            headers
                .get("authorization")
                .and_then(|value| value.to_str().ok()),
            Some("Bearer read-only-installation-token")
        );
        Json(json!({
            "total_count": 2,
            "repositories": [
                {"full_name": "annymsMthd/autofactum-workflows"},
                {"full_name": "annymsMthd/other-workflows"}
            ]
        }))
    }

    fn assert_bearer_jwt(headers: &HeaderMap) {
        let jwt = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap();
        assert_eq!(jwt.split('.').count(), 3);
    }

    async fn mock_github() -> (String, MockGithub) {
        let pem = RsaPrivateKey::new(&mut thread_rng(), 2048)
            .unwrap()
            .to_pkcs8_pem(LineEnding::LF)
            .unwrap()
            .to_string();
        let state = MockGithub {
            pem: Arc::new(pem),
            permissions: Arc::new(RwLock::new(BTreeMap::from([
                ("contents".into(), "read".into()),
                ("metadata".into(), "read".into()),
            ]))),
        };
        let app = Router::new()
            .route(
                "/app-manifests/test-code/conversions",
                post(convert_manifest),
            )
            .route("/app/installations/789", get(installation))
            .route("/app/installations/789/access_tokens", post(token))
            .route("/installation/repositories", get(repositories))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}"), state)
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn manifest_callback_and_repository_selection_are_read_only_and_role_bound(pool: PgPool) {
        let (base_url, mock) = mock_github().await;
        let directory = tempfile::tempdir().unwrap();
        let source_secret = directory
            .path()
            .join("secrets/github-workflow-source-app.pem");
        let target_secret = directory.path().join("secrets/github-app.pem");
        let repository = PgRunRepository::new(pool);
        let service =
            GithubWorkflowSourceSetupService::new(repository.clone(), source_secret.clone())
                .unwrap()
                .with_base_urls(base_url.clone(), base_url);

        let start = service.begin("http://factory.local:8081").await.unwrap();
        let manifest: Value = serde_json::from_str(&start.manifest).unwrap();
        assert_eq!(
            manifest["default_permissions"],
            json!({"contents": "read", "metadata": "read"})
        );
        assert_eq!(manifest["default_events"], json!([]));
        assert_eq!(manifest["public"], false);
        assert_eq!(
            manifest["redirect_url"],
            "http://factory.local:8081/v1/github/workflow-source/setup/callback"
        );
        assert!(!start.manifest.contains("write"));
        assert!(!start.manifest.contains("PRIVATE KEY"));

        let state = reqwest::Url::parse(&start.action_url)
            .unwrap()
            .query_pairs()
            .find(|(name, _)| name == "state")
            .unwrap()
            .1
            .into_owned();
        service
            .complete_manifest(&state, "test-code")
            .await
            .unwrap();
        assert!(!source_secret.exists());
        assert!(!target_secret.exists());
        assert!(
            repository
                .load_github_app_connection()
                .await
                .unwrap()
                .is_none()
        );
        let source = repository
            .load_github_workflow_source_app_connection()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(source.app_slug, "autofactum-source-test");
        assert_eq!(source.repositories, Vec::<String>::new());
        let selected_secret = workflow_source_secret_path(&source_secret, &source.pem_sha256);
        assert!(selected_secret.exists());
        assert!(matches!(
            service.complete_manifest(&state, "test-code").await,
            Err(GithubSetupError::InvalidSetupState)
        ));

        service.verify_installation(789).await.unwrap();
        *mock.permissions.write().await = BTreeMap::from([
            ("contents".into(), "write".into()),
            ("issues".into(), "write".into()),
            ("metadata".into(), "read".into()),
        ]);
        assert!(
            service.settings().await.is_err(),
            "repository discovery must reject a broadened installation grant"
        );
        *mock.permissions.write().await = BTreeMap::from([
            ("contents".into(), "read".into()),
            ("metadata".into(), "read".into()),
        ]);
        let settings = service.settings().await.unwrap();
        assert_eq!(settings.status, "repository_selection_required");
        assert_eq!(settings.available_repositories.len(), 2);
        service
            .set_repositories(vec!["annymsMthd/autofactum-workflows".into()])
            .await
            .unwrap();
        assert_eq!(service.local_settings().await.unwrap().status, "ready");
        let settings_after_put = service.settings().await.unwrap();
        assert_eq!(settings_after_put.status, "ready");
        assert_eq!(
            settings_after_put.repositories,
            vec!["annymsMthd/autofactum-workflows"]
        );
        service.verify_installation(789).await.unwrap();
        assert_eq!(service.local_settings().await.unwrap().status, "ready");
        assert_eq!(
            repository
                .load_github_workflow_source_app_connection()
                .await
                .unwrap()
                .unwrap()
                .repositories,
            vec!["annymsMthd/autofactum-workflows"]
        );
        assert!(
            service
                .set_repositories(vec!["annymsMthd/not-installed".into()])
                .await
                .is_err()
        );
        let preserved = repository
            .load_github_workflow_source_app_connection()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            preserved.repositories,
            vec!["annymsMthd/autofactum-workflows"]
        );
        repository
            .set_github_workflow_source_installation(123, &source.pem_sha256, 790)
            .await
            .unwrap();
        assert!(
            repository
                .set_github_workflow_source_repositories(
                    123,
                    &source.pem_sha256,
                    789,
                    &["annymsMthd/autofactum-workflows".into()],
                )
                .await
                .is_err(),
            "a selection validated for an old installation must not bind to a new one"
        );

        service.disconnect().await.unwrap();
        assert!(!source_secret.exists());
        assert!(!selected_secret.exists());
        assert_eq!(
            service.local_settings().await.unwrap().status,
            "not_configured"
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn candidate_keys_cannot_create_a_mixed_live_reconnect(pool: PgPool) {
        let directory = tempfile::tempdir().unwrap();
        let base = directory
            .path()
            .join("secrets/github-workflow-source-app.pem");
        let repository = PgRunRepository::new(pool);
        let first = GithubWorkflowSourceAppConnectionRecord {
            app_id: 101,
            app_slug: "first".into(),
            installation_id: None,
            repositories: Vec::new(),
            pem_sha256: [1; 32],
        };
        let second = GithubWorkflowSourceAppConnectionRecord {
            app_id: 202,
            app_slug: "second".into(),
            installation_id: None,
            repositories: Vec::new(),
            pem_sha256: [2; 32],
        };
        let first_path = workflow_source_secret_path(&base, &first.pem_sha256);
        let second_path = workflow_source_secret_path(&base, &second.pem_sha256);
        write_secret_atomically(&first_path, b"first-key").unwrap();
        write_secret_atomically(&second_path, b"second-key").unwrap();

        // A crash before activation leaves an unreferenced candidate and the
        // prior database-selected key intact.
        repository
            .save_github_workflow_source_app_connection(&first)
            .await
            .unwrap();
        let live = repository
            .load_github_workflow_source_app_connection()
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            std::fs::read(workflow_source_secret_path(&base, &live.pem_sha256)).unwrap(),
            b"first-key"
        );

        // Concurrent callbacks may choose either complete candidate, but a
        // database digest always resolves to that candidate's matching key.
        let left = repository.clone();
        let right = repository.clone();
        let (left_result, right_result) = tokio::join!(
            left.save_github_workflow_source_app_connection(&first),
            right.save_github_workflow_source_app_connection(&second)
        );
        left_result.unwrap();
        right_result.unwrap();
        let live = repository
            .load_github_workflow_source_app_connection()
            .await
            .unwrap()
            .unwrap();
        let expected = if live.pem_sha256 == first.pem_sha256 {
            b"first-key".as_slice()
        } else {
            assert_eq!(live.pem_sha256, second.pem_sha256);
            b"second-key".as_slice()
        };
        assert_eq!(
            std::fs::read(workflow_source_secret_path(&base, &live.pem_sha256)).unwrap(),
            expected
        );
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn callback_failures_do_not_disclose_state_code_or_response_body(pool: PgPool) {
        let (base_url, _) = mock_github().await;
        let directory = tempfile::tempdir().unwrap();
        let service = GithubWorkflowSourceSetupService::new(
            PgRunRepository::new(pool),
            directory
                .path()
                .join("secrets/github-workflow-source-app.pem"),
        )
        .unwrap()
        .with_base_urls(base_url.clone(), base_url);
        let start = service.begin("http://factory.local:8081").await.unwrap();
        let state = reqwest::Url::parse(&start.action_url)
            .unwrap()
            .query_pairs()
            .find(|(name, _)| name == "state")
            .unwrap()
            .1
            .into_owned();
        let code = "sensitive-missing-code";
        let rendered = service
            .complete_manifest(&state, code)
            .await
            .unwrap_err()
            .to_string();
        assert!(!rendered.contains(&state));
        assert!(!rendered.contains(code));
        assert!(!rendered.contains("not found"));
    }
}
