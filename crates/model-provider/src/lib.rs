pub mod litellm;
pub mod openclaw_a2a;

use std::{
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
};

use autofactum_storage::{ModelProviderConnectionRecord, PgRunRepository, StoreError};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const OPENAI_PROVIDER: &str = "openai";
const OPENAI_API_BASE_URL: &str = "https://api.openai.com/v1";

#[allow(async_fn_in_trait)]
pub trait ModelProvider: Send + Sync {
    async fn models(&self) -> Result<Vec<String>, ModelProviderError>;
}

#[derive(Clone)]
pub struct OpenAiProvider {
    client: Client,
    base_url: String,
    api_key: String,
}

impl OpenAiProvider {
    pub fn new(base_url: String, api_key: String) -> Result<Self, ModelProviderError> {
        if api_key.trim().is_empty() {
            return Err(ModelProviderError::EmptyCredential);
        }
        Ok(Self {
            client: Client::builder()
                .user_agent("autofactum/0.1")
                .build()
                .map_err(|_| ModelProviderError::Http)?,
            base_url,
            api_key,
        })
    }
}

impl ModelProvider for OpenAiProvider {
    async fn models(&self) -> Result<Vec<String>, ModelProviderError> {
        let response = self
            .client
            .get(format!("{}/models", self.base_url.trim_end_matches('/')))
            .bearer_auth(&self.api_key)
            .send()
            .await
            .map_err(|_| ModelProviderError::Http)?;
        if response.status() != StatusCode::OK {
            return Err(ModelProviderError::VerificationRejected(response.status()));
        }
        let response = response
            .json::<ModelsResponse>()
            .await
            .map_err(|_| ModelProviderError::InvalidResponse)?;
        let mut models = response
            .data
            .into_iter()
            .map(|model| model.id)
            .filter(|id| !id.trim().is_empty())
            .collect::<Vec<_>>();
        models.sort();
        models.dedup();
        if models.is_empty() {
            return Err(ModelProviderError::InvalidResponse);
        }
        Ok(models)
    }
}

#[derive(Clone)]
pub struct ModelProviderService {
    repository: PgRunRepository,
    secret_path: PathBuf,
    openai_base_url: String,
}

impl ModelProviderService {
    #[must_use]
    pub fn new(repository: PgRunRepository, secret_path: PathBuf) -> Self {
        Self {
            repository,
            secret_path,
            openai_base_url: OPENAI_API_BASE_URL.into(),
        }
    }

    #[must_use]
    pub fn with_openai_base_url(mut self, base_url: String) -> Self {
        self.openai_base_url = base_url;
        self
    }

    pub async fn configure_openai(
        &self,
        api_key: String,
    ) -> Result<ModelProviderSettings, ModelProviderError> {
        let provider = OpenAiProvider::new(self.openai_base_url.clone(), api_key.clone())?;
        let models = provider.models().await?;
        let selected_model = preferred_model(&models).ok_or(ModelProviderError::InvalidResponse)?;
        let secret_sha256: [u8; 32] = Sha256::digest(api_key.as_bytes()).into();
        let previous = std::fs::read(&self.secret_path).ok();
        write_secret_atomically(&self.secret_path, api_key.as_bytes())?;
        if let Err(error) = self
            .repository
            .save_model_provider_connection(
                OPENAI_PROVIDER,
                &self.openai_base_url,
                selected_model,
                &secret_sha256,
            )
            .await
        {
            restore_secret(&self.secret_path, previous.as_deref())?;
            return Err(error.into());
        }
        Ok(ModelProviderSettings {
            status: "ready",
            provider: OPENAI_PROVIDER,
            selected_model: Some(selected_model.to_owned()),
            available_models: models,
        })
    }

    pub async fn settings(&self) -> Result<ModelProviderSettings, ModelProviderError> {
        let Some(connection) = self
            .repository
            .load_model_provider_connection(OPENAI_PROVIDER)
            .await?
        else {
            return Ok(ModelProviderSettings::not_configured());
        };
        let Ok(api_key) = std::fs::read_to_string(&self.secret_path) else {
            return Ok(ModelProviderSettings::invalid(&connection));
        };
        let actual_digest: [u8; 32] = Sha256::digest(api_key.as_bytes()).into();
        if actual_digest != connection.secret_sha256 {
            return Ok(ModelProviderSettings::invalid(&connection));
        }
        let provider = OpenAiProvider::new(connection.base_url.clone(), api_key)?;
        let Ok(models) = provider.models().await else {
            return Ok(ModelProviderSettings::invalid(&connection));
        };
        if !models.contains(&connection.selected_model) {
            return Ok(ModelProviderSettings::invalid(&connection));
        }
        Ok(ModelProviderSettings {
            status: "ready",
            provider: OPENAI_PROVIDER,
            selected_model: Some(connection.selected_model),
            available_models: models,
        })
    }

    pub async fn set_model(&self, model: &str) -> Result<(), ModelProviderError> {
        let connection = self
            .repository
            .load_model_provider_connection(OPENAI_PROVIDER)
            .await?
            .ok_or(ModelProviderError::NotConfigured)?;
        let api_key = std::fs::read_to_string(&self.secret_path)
            .map_err(|_| ModelProviderError::SecretStorage)?;
        let provider = OpenAiProvider::new(connection.base_url.clone(), api_key)?;
        if !provider
            .models()
            .await?
            .iter()
            .any(|available| available == model)
        {
            return Err(ModelProviderError::ModelUnavailable);
        }
        self.repository
            .save_model_provider_connection(
                OPENAI_PROVIDER,
                &connection.base_url,
                model,
                &connection.secret_sha256,
            )
            .await?;
        Ok(())
    }

    pub async fn disconnect(&self) -> Result<(), ModelProviderError> {
        self.repository
            .delete_model_provider_connection(OPENAI_PROVIDER)
            .await?;
        if self.secret_path.exists() {
            std::fs::remove_file(&self.secret_path)
                .map_err(|_| ModelProviderError::SecretStorage)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ModelProviderSettings {
    pub status: &'static str,
    pub provider: &'static str,
    pub selected_model: Option<String>,
    pub available_models: Vec<String>,
}

impl ModelProviderSettings {
    fn not_configured() -> Self {
        Self {
            status: "not_configured",
            provider: OPENAI_PROVIDER,
            selected_model: None,
            available_models: Vec::new(),
        }
    }

    fn invalid(connection: &ModelProviderConnectionRecord) -> Self {
        Self {
            status: "invalid",
            provider: OPENAI_PROVIDER,
            selected_model: Some(connection.selected_model.clone()),
            available_models: Vec::new(),
        }
    }
}

#[derive(Debug, Error)]
pub enum ModelProviderError {
    #[error("model provider credential is empty")]
    EmptyCredential,
    #[error("model provider is not configured")]
    NotConfigured,
    #[error("selected model is unavailable")]
    ModelUnavailable,
    #[error("model provider secret storage failed")]
    SecretStorage,
    #[error("model provider verification was rejected with status {0}")]
    VerificationRejected(StatusCode),
    #[error("model provider returned an invalid response")]
    InvalidResponse,
    #[error("model provider request failed")]
    Http,
    #[error(transparent)]
    Storage(#[from] StoreError),
}

#[derive(Debug, Deserialize)]
struct ModelsResponse {
    data: Vec<ModelInfo>,
}

#[derive(Debug, Deserialize)]
struct ModelInfo {
    id: String,
}

fn preferred_model(models: &[String]) -> Option<&str> {
    ["gpt-5.2", "gpt-5.1", "gpt-5", "gpt-4.1"]
        .into_iter()
        .find(|candidate| models.iter().any(|model| model == candidate))
        .or_else(|| models.first().map(String::as_str))
}

fn restore_secret(path: &Path, previous: Option<&[u8]>) -> Result<(), ModelProviderError> {
    if let Some(previous) = previous {
        write_secret_atomically(path, previous)
    } else if path.exists() {
        std::fs::remove_file(path).map_err(|_| ModelProviderError::SecretStorage)
    } else {
        Ok(())
    }
}

fn write_secret_atomically(path: &Path, value: &[u8]) -> Result<(), ModelProviderError> {
    let parent = path.parent().ok_or(ModelProviderError::SecretStorage)?;
    std::fs::create_dir_all(parent).map_err(|_| ModelProviderError::SecretStorage)?;
    let temporary = path.with_extension("tmp");
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&temporary)
        .map_err(|_| ModelProviderError::SecretStorage)?;
    file.write_all(value)
        .and_then(|_| file.sync_all())
        .map_err(|_| ModelProviderError::SecretStorage)?;
    std::fs::rename(&temporary, path).map_err(|_| ModelProviderError::SecretStorage)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|_| ModelProviderError::SecretStorage)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use autofactum_storage::PgRunRepository;
    use axum::{Json, Router, extract::State, http::HeaderMap, routing::get};
    use serde_json::{Value, json};
    use sqlx::PgPool;

    use super::{ModelProviderService, OPENAI_PROVIDER};

    #[derive(Clone)]
    struct MockOpenAi {
        calls: Arc<AtomicUsize>,
    }

    async fn models(State(state): State<MockOpenAi>, headers: HeaderMap) -> Json<Value> {
        let authorization = headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .unwrap();
        let credential = authorization.strip_prefix("Bearer ").unwrap();
        assert!(!credential.is_empty());
        state.calls.fetch_add(1, Ordering::SeqCst);
        Json(json!({
            "object": "list",
            "data": [
                {"id": "gpt-4.1", "object": "model"},
                {"id": "gpt-5.2", "object": "model"}
            ]
        }))
    }

    async fn mock_openai() -> (String, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route("/models", get(models))
            .with_state(MockOpenAi {
                calls: calls.clone(),
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}"), calls)
    }

    fn runtime_test_key(label: &str) -> String {
        use std::time::{SystemTime, UNIX_EPOCH};
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        format!("{label}-{nonce:x}")
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn configures_rotates_selects_and_disconnects_without_persisting_secret(pool: PgPool) {
        let (base_url, calls) = mock_openai().await;
        let directory = tempfile::tempdir().unwrap();
        let secret_path = directory.path().join("secrets/openai-api-key");
        let repository = PgRunRepository::new(pool.clone());
        let service = ModelProviderService::new(repository.clone(), secret_path.clone())
            .with_openai_base_url(base_url.clone());

        let first_key = runtime_test_key("first");
        let rotated_key = runtime_test_key("rotated");
        let settings = service.configure_openai(first_key.clone()).await.unwrap();
        assert_eq!(settings.status, "ready");
        assert_eq!(settings.selected_model.as_deref(), Some("gpt-5.2"));
        assert_eq!(std::fs::read_to_string(&secret_path).unwrap(), first_key);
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
            .load_model_provider_connection(OPENAI_PROVIDER)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stored.provider, OPENAI_PROVIDER);
        assert_eq!(stored.selected_model, "gpt-5.2");
        let persisted: String = sqlx::query_scalar(
            "SELECT row_to_json(model_provider_connections)::text
             FROM model_provider_connections WHERE provider = 'openai'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!persisted.contains(&first_key));

        let restarted = ModelProviderService::new(repository.clone(), secret_path.clone())
            .with_openai_base_url(base_url.clone());
        assert_eq!(restarted.settings().await.unwrap().status, "ready");
        restarted.set_model("gpt-4.1").await.unwrap();
        assert_eq!(
            restarted
                .settings()
                .await
                .unwrap()
                .selected_model
                .as_deref(),
            Some("gpt-4.1")
        );

        restarted
            .configure_openai(rotated_key.clone())
            .await
            .unwrap();
        assert_eq!(std::fs::read_to_string(&secret_path).unwrap(), rotated_key);
        std::fs::write(&secret_path, "tampered-key").unwrap();
        assert_eq!(restarted.settings().await.unwrap().status, "invalid");

        restarted.disconnect().await.unwrap();
        assert!(!secret_path.exists());
        assert_eq!(restarted.settings().await.unwrap().status, "not_configured");
        assert!(calls.load(Ordering::SeqCst) >= 5);
    }
}
