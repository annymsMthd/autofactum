use std::{
    fs::OpenOptions,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use autofactum_storage::{ModelProviderConnectionRecord, PgRunRepository, StoreError};
use reqwest::{Client, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const OPENCLAW_A2A_PROVIDER: &str = "openclaw-a2a";

#[derive(Clone)]
pub struct OpenClawA2aClient {
    client: Client,
    endpoint: String,
    token: String,
    poll_interval: Duration,
    task_deadline: Duration,
    response_limit: Option<usize>,
}

impl OpenClawA2aClient {
    pub fn new(endpoint: String, token: String) -> Result<Self, OpenClawA2aError> {
        validate_endpoint(&endpoint)?;
        if token.trim().is_empty() {
            return Err(OpenClawA2aError::EmptyCredential);
        }
        Ok(Self {
            client: Client::builder()
                .user_agent("autofactum/0.1")
                .build()
                .map_err(|_| OpenClawA2aError::Http)?,
            endpoint,
            token,
            poll_interval: Duration::from_secs(2),
            task_deadline: Duration::from_secs(30 * 60),
            response_limit: None,
        })
    }

    #[must_use]
    pub fn with_polling(mut self, poll_interval: Duration, task_deadline: Duration) -> Self {
        self.poll_interval = poll_interval;
        self.task_deadline = task_deadline;
        self
    }

    /// Bound each successful JSON-RPC response before deserializing it.
    #[must_use]
    pub fn with_response_limit(mut self, bytes: usize) -> Self {
        self.response_limit = Some(bytes);
        self
    }

    pub async fn send(
        &self,
        message_id: &str,
        context_id: Option<&str>,
        message: &str,
    ) -> Result<OpenClawA2aReply, OpenClawA2aError> {
        if message_id.trim().is_empty() || message.trim().is_empty() {
            return Err(OpenClawA2aError::InvalidRequest);
        }
        let mut message_value = json!({
            "messageId": message_id,
            "role": "ROLE_USER",
            "parts": [{"text": message}],
        });
        if let Some(context_id) = context_id {
            message_value["contextId"] = Value::String(context_id.to_owned());
        }
        let task = self
            .request_task(message_id, "SendMessage", json!({"message": message_value}))
            .await?;
        self.wait_for_task(task).await
    }

    async fn wait_for_task(&self, mut task: A2aTask) -> Result<OpenClawA2aReply, OpenClawA2aError> {
        let started = Instant::now();
        loop {
            match task.status.state.as_str() {
                "TASK_STATE_COMPLETED" => return completed_reply(task),
                "TASK_STATE_FAILED" => return Err(OpenClawA2aError::TaskFailed),
                "TASK_STATE_REJECTED" => return Err(OpenClawA2aError::TaskRejected),
                "TASK_STATE_CANCELED" => return Err(OpenClawA2aError::TaskCanceled),
                "TASK_STATE_SUBMITTED" | "TASK_STATE_WORKING" => {}
                _ => return Err(OpenClawA2aError::TaskIncomplete),
            }
            let elapsed = started.elapsed();
            if elapsed >= self.task_deadline {
                return Err(OpenClawA2aError::TaskTimeout);
            }
            tokio::time::sleep(self.poll_interval.min(self.task_deadline - elapsed)).await;
            let task_id = task.id.clone();
            task = self
                .request_task(&format!("get-{task_id}"), "GetTask", json!({"id": task_id}))
                .await?;
        }
    }

    async fn request_task(
        &self,
        request_id: &str,
        method: &str,
        params: Value,
    ) -> Result<A2aTask, OpenClawA2aError> {
        let mut request = self.client.post(&self.endpoint);
        if self.response_limit.is_some() {
            request = request.timeout(self.task_deadline);
        }
        let mut response = request
            .bearer_auth(&self.token)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": request_id,
                "method": method,
                "params": params,
            }))
            .send()
            .await
            .map_err(|_| OpenClawA2aError::Http)?;
        if response.status() == StatusCode::UNAUTHORIZED
            || response.status() == StatusCode::FORBIDDEN
        {
            return Err(OpenClawA2aError::AuthenticationRejected);
        }
        if response.status() != StatusCode::OK {
            return Err(OpenClawA2aError::RequestRejected(response.status()));
        }
        let response: JsonRpcResponse = if let Some(limit) = self.response_limit {
            if response
                .content_length()
                .is_some_and(|length| length > limit as u64)
            {
                return Err(OpenClawA2aError::ResponseTooLarge);
            }
            let mut body = Vec::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| OpenClawA2aError::Http)? {
                if chunk.len() > limit - body.len() {
                    return Err(OpenClawA2aError::ResponseTooLarge);
                }
                body.extend_from_slice(&chunk);
            }
            serde_json::from_slice(&body).map_err(|_| OpenClawA2aError::InvalidResponse)?
        } else {
            response
                .json()
                .await
                .map_err(|_| OpenClawA2aError::InvalidResponse)?
        };
        if response.error.is_some() {
            return Err(OpenClawA2aError::RpcRejected);
        }
        response
            .result
            .map(JsonRpcResult::into_task)
            .transpose()?
            .ok_or(OpenClawA2aError::InvalidResponse)
    }
}

fn completed_reply(task: A2aTask) -> Result<OpenClawA2aReply, OpenClawA2aError> {
    let output = task
        .artifacts
        .iter()
        .flat_map(|artifact| artifact.parts.iter())
        .filter_map(|part| part.text.as_deref())
        .collect::<Vec<_>>()
        .join("\n");
    if output.trim().is_empty() {
        return Err(OpenClawA2aError::InvalidResponse);
    }
    Ok(OpenClawA2aReply {
        task_id: task.id,
        context_id: task.context_id,
        output,
    })
}

#[derive(Clone)]
pub struct OpenClawA2aService {
    repository: PgRunRepository,
    secret_path: PathBuf,
}

impl OpenClawA2aService {
    #[must_use]
    pub fn new(repository: PgRunRepository, secret_path: PathBuf) -> Self {
        Self {
            repository,
            secret_path,
        }
    }

    pub async fn configure(
        &self,
        endpoint: String,
        agent_id: String,
        token: String,
    ) -> Result<OpenClawA2aSettings, OpenClawA2aError> {
        if agent_id.trim().is_empty() {
            return Err(OpenClawA2aError::InvalidRequest);
        }
        let client = OpenClawA2aClient::new(endpoint.clone(), token.clone())?;
        let probe_id = format!("autofactum-probe-{}", uuid::Uuid::now_v7());
        let reply = client
            .send(
                &probe_id,
                None,
                "Reply with exactly OPENCLAW_READY. Do not use tools.",
            )
            .await?;
        if reply.output.trim() != "OPENCLAW_READY" {
            return Err(OpenClawA2aError::ProbeMismatch);
        }
        let secret_sha256: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        let previous = std::fs::read(&self.secret_path).ok();
        write_secret_atomically(&self.secret_path, token.as_bytes())?;
        if let Err(error) = self
            .repository
            .save_model_provider_connection(
                OPENCLAW_A2A_PROVIDER,
                &endpoint,
                &agent_id,
                &secret_sha256,
            )
            .await
        {
            restore_secret(&self.secret_path, previous.as_deref())?;
            return Err(error.into());
        }
        Ok(OpenClawA2aSettings::ready(endpoint, agent_id))
    }

    pub async fn settings(&self) -> Result<OpenClawA2aSettings, OpenClawA2aError> {
        let Some(connection) = self
            .repository
            .load_model_provider_connection(OPENCLAW_A2A_PROVIDER)
            .await?
        else {
            return Ok(OpenClawA2aSettings::not_configured());
        };
        let Ok(token) = std::fs::read_to_string(&self.secret_path) else {
            return Ok(OpenClawA2aSettings::invalid(&connection));
        };
        let actual_digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        if actual_digest != connection.secret_sha256 {
            return Ok(OpenClawA2aSettings::invalid(&connection));
        }
        if OpenClawA2aClient::new(connection.base_url.clone(), token).is_err() {
            return Ok(OpenClawA2aSettings::invalid(&connection));
        }
        Ok(OpenClawA2aSettings::ready(
            connection.base_url,
            connection.selected_model,
        ))
    }

    pub async fn invoke(
        &self,
        message_id: &str,
        context_id: Option<&str>,
        message: &str,
    ) -> Result<OpenClawA2aReply, OpenClawA2aError> {
        self.invoke_with_response_limit(message_id, context_id, message, None)
            .await
    }

    pub async fn invoke_with_response_limit(
        &self,
        message_id: &str,
        context_id: Option<&str>,
        message: &str,
        response_limit: Option<usize>,
    ) -> Result<OpenClawA2aReply, OpenClawA2aError> {
        let connection = self.connection().await?;
        let token = std::fs::read_to_string(&self.secret_path)
            .map_err(|_| OpenClawA2aError::SecretStorage)?;
        let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
        if digest != connection.secret_sha256 {
            return Err(OpenClawA2aError::SecretMismatch);
        }
        let mut client = OpenClawA2aClient::new(connection.base_url, token)?;
        if let Some(limit) = response_limit {
            client = client.with_response_limit(limit);
        }
        client.send(message_id, context_id, message).await
    }

    pub async fn disconnect(&self) -> Result<(), OpenClawA2aError> {
        self.repository
            .delete_model_provider_connection(OPENCLAW_A2A_PROVIDER)
            .await?;
        if self.secret_path.exists() {
            std::fs::remove_file(&self.secret_path).map_err(|_| OpenClawA2aError::SecretStorage)?;
        }
        Ok(())
    }

    async fn connection(&self) -> Result<ModelProviderConnectionRecord, OpenClawA2aError> {
        self.repository
            .load_model_provider_connection(OPENCLAW_A2A_PROVIDER)
            .await?
            .ok_or(OpenClawA2aError::NotConfigured)
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OpenClawA2aSettings {
    pub status: &'static str,
    pub provider: &'static str,
    pub endpoint: Option<String>,
    pub agent_id: Option<String>,
}

impl OpenClawA2aSettings {
    fn not_configured() -> Self {
        Self {
            status: "not_configured",
            provider: OPENCLAW_A2A_PROVIDER,
            endpoint: None,
            agent_id: None,
        }
    }

    fn ready(endpoint: String, agent_id: String) -> Self {
        Self {
            status: "ready",
            provider: OPENCLAW_A2A_PROVIDER,
            endpoint: Some(endpoint),
            agent_id: Some(agent_id),
        }
    }

    fn invalid(connection: &ModelProviderConnectionRecord) -> Self {
        Self {
            status: "invalid",
            provider: OPENCLAW_A2A_PROVIDER,
            endpoint: Some(connection.base_url.clone()),
            agent_id: Some(connection.selected_model.clone()),
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct OpenClawA2aReply {
    pub task_id: String,
    pub context_id: String,
    pub output: String,
}

#[derive(Debug, Error)]
pub enum OpenClawA2aError {
    #[error("OpenClaw A2A credential is empty")]
    EmptyCredential,
    #[error("OpenClaw A2A request is invalid")]
    InvalidRequest,
    #[error("OpenClaw A2A endpoint is invalid")]
    InvalidEndpoint,
    #[error("OpenClaw A2A is not configured")]
    NotConfigured,
    #[error("OpenClaw A2A secret storage failed")]
    SecretStorage,
    #[error("OpenClaw A2A secret does not match its stored fingerprint")]
    SecretMismatch,
    #[error("OpenClaw A2A authentication was rejected")]
    AuthenticationRejected,
    #[error("OpenClaw A2A request was rejected with status {0}")]
    RequestRejected(StatusCode),
    #[error("OpenClaw A2A JSON-RPC request was rejected")]
    RpcRejected,
    #[error("OpenClaw A2A task failed")]
    TaskFailed,
    #[error("OpenClaw A2A task was rejected")]
    TaskRejected,
    #[error("OpenClaw A2A task was canceled")]
    TaskCanceled,
    #[error("OpenClaw A2A task did not complete before its deadline")]
    TaskTimeout,
    #[error("OpenClaw A2A task requires unsupported interaction")]
    TaskIncomplete,
    #[error("OpenClaw A2A returned an invalid response")]
    InvalidResponse,
    #[error("OpenClaw A2A response exceeded its wire limit")]
    ResponseTooLarge,
    #[error("OpenClaw A2A readiness probe returned unexpected output")]
    ProbeMismatch,
    #[error("OpenClaw A2A request failed")]
    Http,
    #[error(transparent)]
    Storage(#[from] StoreError),
}

#[derive(Debug, Deserialize)]
struct JsonRpcResponse {
    result: Option<JsonRpcResult>,
    error: Option<Value>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum JsonRpcResult {
    Message { task: A2aTask },
    Task(A2aTask),
}

impl JsonRpcResult {
    fn into_task(self) -> Result<A2aTask, OpenClawA2aError> {
        match self {
            Self::Message { task } | Self::Task(task) => Ok(task),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct A2aTask {
    id: String,
    context_id: String,
    status: A2aStatus,
    #[serde(default)]
    artifacts: Vec<A2aArtifact>,
}

#[derive(Debug, Deserialize)]
struct A2aStatus {
    state: String,
}

#[derive(Debug, Deserialize)]
struct A2aArtifact {
    #[serde(default)]
    parts: Vec<A2aPart>,
}

#[derive(Debug, Deserialize)]
struct A2aPart {
    text: Option<String>,
}

fn validate_endpoint(endpoint: &str) -> Result<(), OpenClawA2aError> {
    let url = Url::parse(endpoint).map_err(|_| OpenClawA2aError::InvalidEndpoint)?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(OpenClawA2aError::InvalidEndpoint);
    }
    if url.path() != "/a2a/v1" {
        return Err(OpenClawA2aError::InvalidEndpoint);
    }
    Ok(())
}

fn restore_secret(path: &Path, previous: Option<&[u8]>) -> Result<(), OpenClawA2aError> {
    if let Some(previous) = previous {
        write_secret_atomically(path, previous)
    } else if path.exists() {
        std::fs::remove_file(path).map_err(|_| OpenClawA2aError::SecretStorage)
    } else {
        Ok(())
    }
}

fn write_secret_atomically(path: &Path, value: &[u8]) -> Result<(), OpenClawA2aError> {
    let parent = path.parent().ok_or(OpenClawA2aError::SecretStorage)?;
    std::fs::create_dir_all(parent).map_err(|_| OpenClawA2aError::SecretStorage)?;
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
        .map_err(|_| OpenClawA2aError::SecretStorage)?;
    file.write_all(value)
        .and_then(|_| file.sync_all())
        .map_err(|_| OpenClawA2aError::SecretStorage)?;
    std::fs::rename(&temporary, path).map_err(|_| OpenClawA2aError::SecretStorage)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
            .map_err(|_| OpenClawA2aError::SecretStorage)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    use autofactum_storage::PgRunRepository;
    use axum::{
        Json, Router,
        extract::State,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use serde_json::{Value, json};
    use sqlx::PgPool;

    use super::{OPENCLAW_A2A_PROVIDER, OpenClawA2aClient, OpenClawA2aError, OpenClawA2aService};

    #[derive(Clone)]
    struct MockA2a {
        token: Arc<String>,
        calls: Arc<AtomicUsize>,
        replies: Arc<Mutex<HashMap<String, Value>>>,
        polls: Arc<Mutex<HashMap<String, usize>>>,
    }

    async fn send_message(
        State(state): State<MockA2a>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        let expected = format!("Bearer {}", state.token);
        if headers
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            != Some(expected.as_str())
        {
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({"error": "unauthorized"})),
            );
        }
        if body["method"] == "GetTask" {
            let task_id = body["params"]["id"].as_str().unwrap().to_owned();
            let mut polls = state.polls.lock().unwrap();
            let count = polls.entry(task_id.clone()).or_default();
            *count += 1;
            let completed = task_id != "task-never" && *count >= 2;
            let (task_state, artifacts) = if completed {
                (
                    "TASK_STATE_COMPLETED",
                    json!([{"artifactId": "answer", "parts": [{"text": "answer:working"}]}]),
                )
            } else {
                ("TASK_STATE_WORKING", json!([]))
            };
            return (
                StatusCode::OK,
                Json(json!({
                    "jsonrpc": "2.0",
                    "id": body["id"],
                    "result": {
                        "id": task_id,
                        "contextId": "context-working",
                        "status": {"state": task_state},
                        "artifacts": artifacts,
                        "history": []
                    }
                })),
            );
        }
        let message = &body["params"]["message"];
        let message_id = message["messageId"].as_str().unwrap().to_owned();
        if let Some(reply) = state.replies.lock().unwrap().get(&message_id).cloned() {
            return (StatusCode::OK, Json(reply));
        }
        state.calls.fetch_add(1, Ordering::SeqCst);
        let text = message["parts"][0]["text"].as_str().unwrap();
        if text == "malformed" {
            return (
                StatusCode::OK,
                Json(json!({"jsonrpc": "2.0", "id": message_id})),
            );
        }
        let context_id = message["contextId"]
            .as_str()
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("context-{message_id}"));
        let (task_state, artifacts) = match text {
            "fail" => ("TASK_STATE_FAILED", json!([])),
            "reject" => ("TASK_STATE_REJECTED", json!([])),
            "working" | "never" => ("TASK_STATE_WORKING", json!([])),
            "Reply with exactly OPENCLAW_READY. Do not use tools." => (
                "TASK_STATE_COMPLETED",
                json!([{"artifactId": "probe", "parts": [{"text": "OPENCLAW_READY"}]}]),
            ),
            _ => (
                "TASK_STATE_COMPLETED",
                json!([{"artifactId": "answer", "parts": [{"text": format!("answer:{text}")}]}]),
            ),
        };
        let reply = json!({
            "jsonrpc": "2.0",
            "id": message_id,
            "result": {
                "task": {
                    "id": format!("task-{message_id}"),
                    "contextId": context_id,
                    "status": {"state": task_state},
                    "artifacts": artifacts,
                    "history": []
                }
            }
        });
        state
            .replies
            .lock()
            .unwrap()
            .insert(message_id, reply.clone());
        (StatusCode::OK, Json(reply))
    }

    #[tokio::test]
    async fn response_wire_limit_applies_to_submission_and_chunked_polling() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        const LIMIT: usize = 512;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/a2a/v1", listener.local_addr().unwrap());
        tokio::spawn(async move {
            for (state, output, chunked) in [
                ("TASK_STATE_COMPLETED", "small".into(), false),
                ("TASK_STATE_COMPLETED", "\n".repeat(LIMIT), false),
                ("TASK_STATE_COMPLETED", "x".repeat(LIMIT), true),
                ("TASK_STATE_WORKING", String::new(), false),
                ("TASK_STATE_COMPLETED", "y".repeat(LIMIT), true),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = [0; 4096];
                let n = socket.read(&mut request).await.unwrap();
                assert!(n > 0);
                let body = json!({
                    "result": {"id":"task", "contextId":"ctx", "status":{"state":state},
                    "artifacts":[{"parts":[{"text":output}]}]}
                })
                .to_string();
                let reply = if chunked {
                    let mut reply = "HTTP/1.1 200 OK\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n".to_string();
                    for chunk in body.as_bytes().chunks(220) {
                        reply.push_str(&format!(
                            "{:x}\r\n{}\r\n",
                            chunk.len(),
                            std::str::from_utf8(chunk).unwrap()
                        ));
                    }
                    reply + "0\r\n\r\n"
                } else {
                    format!(
                        "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    )
                };
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        let client = OpenClawA2aClient::new(url, "fixture-token".into())
            .unwrap()
            .with_polling(Duration::ZERO, Duration::from_secs(5))
            .with_response_limit(LIMIT);

        assert_eq!(
            client.send("ok", None, "small").await.unwrap().output,
            "small"
        );
        for message in ["oversize-fixed", "oversize-stream", "poll"] {
            assert!(
                matches!(
                    client.send(message, None, message).await,
                    Err(OpenClawA2aError::ResponseTooLarge)
                ),
                "{message}"
            );
        }
    }

    fn runtime_test_token() -> String {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        format!("a2a-{nonce:x}")
    }

    async fn mock_a2a() -> (String, String, Arc<AtomicUsize>) {
        let token = runtime_test_token();
        let calls = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route("/a2a/v1", post(send_message))
            .with_state(MockA2a {
                token: Arc::new(token.clone()),
                calls: calls.clone(),
                replies: Arc::new(Mutex::new(HashMap::new())),
                polls: Arc::new(Mutex::new(HashMap::new())),
            });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (format!("http://{address}/a2a/v1"), token, calls)
    }

    #[sqlx::test(migrations = "../storage/migrations")]
    async fn configures_invokes_replays_and_disconnects_without_persisting_token(pool: PgPool) {
        let (endpoint, token, calls) = mock_a2a().await;
        let directory = tempfile::tempdir().unwrap();
        let secret_path = directory.path().join("secrets/openclaw-a2a-token");
        let repository = PgRunRepository::new(pool.clone());
        let service = OpenClawA2aService::new(repository.clone(), secret_path.clone());

        let settings = service
            .configure(endpoint.clone(), "autofactum-runtime".into(), token.clone())
            .await
            .unwrap();
        assert_eq!(settings.status, "ready");
        assert_eq!(settings.agent_id.as_deref(), Some("autofactum-runtime"));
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
        let persisted: String = sqlx::query_scalar(
            "SELECT row_to_json(model_provider_connections)::text
             FROM model_provider_connections WHERE provider = 'openclaw-a2a'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!persisted.contains(&token));

        let restarted = OpenClawA2aService::new(repository, secret_path.clone());
        assert_eq!(restarted.settings().await.unwrap().status, "ready");
        let first = restarted
            .invoke("message-1", Some("run-1"), "inspect issue")
            .await
            .unwrap();
        let replay = restarted
            .invoke("message-1", Some("run-1"), "inspect issue")
            .await
            .unwrap();
        assert_eq!(first, replay);
        assert_eq!(first.output, "answer:inspect issue");
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        assert!(matches!(
            restarted.invoke("failed", None, "fail").await.unwrap_err(),
            OpenClawA2aError::TaskFailed
        ));
        assert!(matches!(
            restarted
                .invoke("rejected", None, "reject")
                .await
                .unwrap_err(),
            OpenClawA2aError::TaskRejected
        ));
        let working = restarted.invoke("working", None, "working").await.unwrap();
        assert_eq!(working.task_id, "task-working");
        assert_eq!(working.output, "answer:working");

        let timeout = OpenClawA2aClient::new(endpoint.clone(), token.clone())
            .unwrap()
            .with_polling(Duration::from_millis(1), Duration::from_millis(5));
        assert!(matches!(
            timeout.send("never", None, "never").await.unwrap_err(),
            OpenClawA2aError::TaskTimeout
        ));
        assert!(matches!(
            restarted
                .invoke("malformed", None, "malformed")
                .await
                .unwrap_err(),
            OpenClawA2aError::InvalidResponse
        ));

        let wrong = OpenClawA2aClient::new(endpoint, runtime_test_token()).unwrap();
        assert!(matches!(
            wrong.send("wrong-auth", None, "hello").await.unwrap_err(),
            OpenClawA2aError::AuthenticationRejected
        ));

        std::fs::write(&secret_path, "tampered").unwrap();
        assert_eq!(restarted.settings().await.unwrap().status, "invalid");
        restarted.disconnect().await.unwrap();
        assert!(!secret_path.exists());
        assert_eq!(restarted.settings().await.unwrap().status, "not_configured");
        assert!(pool.acquire().await.is_ok());
        assert_eq!(OPENCLAW_A2A_PROVIDER, "openclaw-a2a");
    }
}
