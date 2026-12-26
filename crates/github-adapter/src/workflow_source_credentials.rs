use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use autofactum_storage::{GithubWorkflowSourceAppConnectionRecord, PgRunRepository};
use tokio::sync::Mutex;

use crate::{
    GithubAppConfig, GithubAppCredentialProvider, GithubCredentialHealth, GithubCredentialProvider,
    GithubOutputError, GithubToken, workflow_source_setup::workflow_source_secret_path,
};

fn workflow_source_permissions() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("contents".into(), "read".into()),
        ("metadata".into(), "read".into()),
    ])
}

#[derive(Clone)]
pub struct StoredGithubWorkflowSourceCredentialProvider {
    repository: PgRunRepository,
    secret_path: PathBuf,
    api_base_url: String,
    cache: Arc<Mutex<Option<StoredWorkflowSourceProviderCache>>>,
}

impl StoredGithubWorkflowSourceCredentialProvider {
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

    pub async fn health(&self) -> Result<GithubCredentialHealth, GithubOutputError> {
        let provider = self.provider().await?;
        let connection = self
            .repository
            .load_github_workflow_source_app_connection()
            .await
            .map_err(GithubOutputError::Storage)?
            .ok_or(GithubOutputError::CredentialResolution)?;
        let mut earliest_expiry = i64::MAX;
        for repository in &connection.repositories {
            let health = provider
                .health(repository)
                .await
                .map_err(|_| GithubOutputError::CredentialResolution)?;
            earliest_expiry = earliest_expiry.min(health.expires_at_unix);
        }
        if earliest_expiry == i64::MAX {
            return Err(GithubOutputError::CredentialResolution);
        }
        Ok(GithubCredentialHealth {
            status: "ready",
            expires_at_unix: earliest_expiry,
        })
    }

    async fn provider(&self) -> Result<GithubAppCredentialProvider, GithubOutputError> {
        let connection = self
            .repository
            .load_github_workflow_source_app_connection()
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
            workflow_source_secret_path(&self.secret_path, &connection.pem_sha256),
        )
        .with_permissions(workflow_source_permissions())
        .requiring_exact_permissions()
        .requiring_private_key_sha256(connection.pem_sha256);
        config.api_base_url = self.api_base_url.clone();
        let provider = GithubAppCredentialProvider::new(config)
            .map_err(|_| GithubOutputError::CredentialResolution)?;
        *cache = Some(StoredWorkflowSourceProviderCache {
            connection,
            provider: provider.clone(),
        });
        Ok(provider)
    }
}

impl crate::GithubWorkflowSourceCredential for StoredGithubWorkflowSourceCredentialProvider {}

impl GithubCredentialProvider for StoredGithubWorkflowSourceCredentialProvider {
    async fn resolve(&self, repository: &str) -> Result<GithubToken, GithubOutputError> {
        self.provider().await?.resolve(repository).await
    }
}

struct StoredWorkflowSourceProviderCache {
    connection: GithubWorkflowSourceAppConnectionRecord,
    provider: GithubAppCredentialProvider,
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        },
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
    use sha2::{Digest, Sha256};
    use sqlx::PgPool;
    use tokio::sync::RwLock;

    use super::StoredGithubWorkflowSourceCredentialProvider;
    use crate::{GithubCredentialProvider, workflow_source_setup::workflow_source_secret_path};
    use autofactum_storage::{GithubWorkflowSourceAppConnectionRecord, PgRunRepository};

    #[derive(Clone)]
    struct MockGithub {
        calls: Arc<AtomicUsize>,
        permissions: Arc<RwLock<BTreeMap<String, String>>>,
    }

    async fn installation_grant(
        State(state): State<MockGithub>,
        headers: HeaderMap,
    ) -> Json<Value> {
        let jwt = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap();
        assert_eq!(jwt.split('.').count(), 3);
        Json(json!({
            "id": 456,
            "app_id": 123,
            "permissions": state.permissions.read().await.clone()
        }))
    }

    async fn issue_token(
        State(state): State<MockGithub>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        let call = state.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let jwt = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .unwrap();
        assert_eq!(jwt.split('.').count(), 3);
        assert_eq!(body["repositories"], json!(["autofactum-workflows"]));
        assert_eq!(
            body["permissions"],
            json!({"contents": "read", "metadata": "read"})
        );
        (
            StatusCode::CREATED,
            Json(json!({
                "token": format!("source-token-{call}"),
                "expires_at": "2099-01-01T00:00:00Z",
                "permissions": state.permissions.read().await.clone()
            })),
        )
    }

    async fn mock_github() -> (String, MockGithub) {
        let state = MockGithub {
            calls: Arc::new(AtomicUsize::new(0)),
            permissions: Arc::new(RwLock::new(BTreeMap::from([
                ("contents".into(), "read".into()),
                ("metadata".into(), "read".into()),
            ]))),
        };
        let app = Router::new()
            .route("/app/installations/{id}", get(installation_grant))
            .route("/app/installations/{id}/access_tokens", post(issue_token))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}"), state)
    }

    fn private_key() -> String {
        RsaPrivateKey::new(&mut thread_rng(), 2048)
            .unwrap()
            .to_pkcs8_pem(LineEnding::LF)
            .unwrap()
            .to_string()
    }

    fn write_selected_key(base: &std::path::Path, key: &str) -> [u8; 32] {
        let digest: [u8; 32] = Sha256::digest(key.as_bytes()).into();
        std::fs::write(workflow_source_secret_path(base, &digest), key).unwrap();
        digest
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn provider_is_read_only_scoped_rotation_aware_and_never_falls_back(pool: PgPool) {
        let (base_url, mock) = mock_github().await;
        let directory = tempfile::tempdir().unwrap();
        let secret_path = directory
            .path()
            .join("secrets/github-workflow-source-app.pem");
        std::fs::create_dir_all(secret_path.parent().unwrap()).unwrap();
        let first_key = private_key();
        let first_digest = write_selected_key(&secret_path, &first_key);
        let repository = PgRunRepository::new(pool);
        repository
            .save_github_app_connection(999, "target-only", &[9_u8; 32])
            .await
            .unwrap();
        let provider = StoredGithubWorkflowSourceCredentialProvider::new(
            repository.clone(),
            secret_path.clone(),
        )
        .with_api_base_url(base_url);

        assert!(provider.resolve("annymsMthd/autofactum").await.is_err());
        repository
            .save_github_workflow_source_app_connection(&GithubWorkflowSourceAppConnectionRecord {
                app_id: 123,
                app_slug: "source".into(),
                installation_id: None,
                repositories: vec!["annymsMthd/autofactum-workflows".into()],
                pem_sha256: [1_u8; 32],
            })
            .await
            .unwrap();
        assert!(
            provider
                .resolve("annymsMthd/autofactum-workflows")
                .await
                .is_err()
        );

        let configured = GithubWorkflowSourceAppConnectionRecord {
            app_id: 123,
            app_slug: "source".into(),
            installation_id: Some(456),
            repositories: vec!["annymsMthd/autofactum-workflows".into()],
            pem_sha256: first_digest,
        };
        repository
            .save_github_workflow_source_app_connection(&configured)
            .await
            .unwrap();
        provider
            .resolve("annymsMthd/autofactum-workflows")
            .await
            .unwrap();
        assert_eq!(mock.calls.load(Ordering::SeqCst), 1);
        assert!(provider.resolve("annymsMthd/uncovered").await.is_err());
        assert!(provider.resolve("annymsMthd/autofactum").await.is_err());
        assert_eq!(mock.calls.load(Ordering::SeqCst), 1);

        let selected = workflow_source_secret_path(&secret_path, &first_digest);
        std::fs::write(&selected, private_key()).unwrap();
        assert!(
            provider
                .resolve("annymsMthd/autofactum-workflows")
                .await
                .is_err(),
            "a warm cached provider must reject replaced selected-key bytes"
        );
        assert_eq!(mock.calls.load(Ordering::SeqCst), 1);
        std::fs::write(&selected, &first_key).unwrap();

        *mock.permissions.write().await = BTreeMap::from([
            ("contents".into(), "write".into()),
            ("issues".into(), "write".into()),
            ("metadata".into(), "read".into()),
        ]);
        let second_digest = write_selected_key(&secret_path, &private_key());
        repository
            .save_github_workflow_source_app_connection(&GithubWorkflowSourceAppConnectionRecord {
                app_id: 123,
                app_slug: "source-rotated".into(),
                installation_id: Some(456),
                repositories: vec!["annymsMthd/autofactum-workflows".into()],
                pem_sha256: second_digest,
            })
            .await
            .unwrap();
        assert!(
            provider
                .resolve("annymsMthd/autofactum-workflows")
                .await
                .is_err(),
            "a broader installation permission map must fail closed before token issuance"
        );
        assert_eq!(mock.calls.load(Ordering::SeqCst), 1);

        *mock.permissions.write().await = BTreeMap::from([
            ("contents".into(), "read".into()),
            ("metadata".into(), "read".into()),
        ]);
        let third_digest = write_selected_key(&secret_path, &private_key());
        repository
            .save_github_workflow_source_app_connection(&GithubWorkflowSourceAppConnectionRecord {
                app_id: 123,
                app_slug: "source-rotated-again".into(),
                installation_id: Some(456),
                repositories: vec!["annymsMthd/autofactum-workflows".into()],
                pem_sha256: third_digest,
            })
            .await
            .unwrap();
        provider
            .resolve("annymsMthd/autofactum-workflows")
            .await
            .unwrap();
        assert_eq!(mock.calls.load(Ordering::SeqCst), 2);

        let missing_digest = [4_u8; 32];
        repository
            .save_github_workflow_source_app_connection(&GithubWorkflowSourceAppConnectionRecord {
                app_id: 123,
                app_slug: "source-missing-key".into(),
                installation_id: Some(456),
                repositories: vec!["annymsMthd/autofactum-workflows".into()],
                pem_sha256: missing_digest,
            })
            .await
            .unwrap();
        assert!(
            provider
                .resolve("annymsMthd/autofactum-workflows")
                .await
                .is_err(),
            "a missing selected key must fail closed without legacy fallback"
        );
        std::fs::write(
            workflow_source_secret_path(&secret_path, &missing_digest),
            private_key(),
        )
        .unwrap();
        assert!(
            provider
                .resolve("annymsMthd/autofactum-workflows")
                .await
                .is_err(),
            "selected key bytes must match the persisted digest"
        );
        assert_eq!(mock.calls.load(Ordering::SeqCst), 2);
    }
}
