use std::{
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use axum::{Json, Router, extract::State, http::StatusCode, routing::get};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{io::AsyncWriteExt, process::Command, time::timeout};

const MAX_SCRIPT_BYTES: usize = 1024 * 1024;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

#[derive(Clone)]
struct RunnerState {
    runtime_sha256: Arc<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExecuteRequest {
    machine: String,
    script: String,
    #[serde(default)]
    args: Vec<String>,
    input: Value,
    timeout_seconds: u64,
}

#[derive(Debug, Serialize)]
struct ExecuteResponse {
    output: Value,
    runtime_sha256: String,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let digest = runtime_digest()?;
    let state = RunnerState {
        runtime_sha256: Arc::new(digest),
    };
    let app = Router::new()
        .route("/health", get(|| async { Json(json!({"status": "ok"})) }))
        .route("/execute", axum::routing::post(execute))
        .with_state(state);
    let address: SocketAddr = std::env::var("BIND_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:4000".into())
        .parse()?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    axum::serve(listener, app).await?;
    Ok(())
}

async fn execute(
    State(state): State<RunnerState>,
    Json(request): Json<ExecuteRequest>,
) -> Result<Json<ExecuteResponse>, (StatusCode, Json<Value>)> {
    if request.script.is_empty()
        || request.script.len() > MAX_SCRIPT_BYTES
        || request.args.len() > 128
        || !(1..=3600).contains(&request.timeout_seconds)
    {
        return Err(error(StatusCode::BAD_REQUEST, "invalid script request"));
    }
    let interpreter = match request.machine.as_str() {
        "script.shell" => "/bin/bash",
        "script.python" => "/usr/bin/python3",
        _ => return Err(error(StatusCode::BAD_REQUEST, "unsupported script machine")),
    };
    let directory = tempfile::Builder::new()
        .prefix("autofactum-script-")
        .tempdir()
        .map_err(internal)?;
    let extension = if request.machine == "script.python" {
        "py"
    } else {
        "sh"
    };
    let script_path = directory.path().join(format!("run.{extension}"));
    tokio::fs::write(&script_path, request.script.as_bytes())
        .await
        .map_err(internal)?;
    std::fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o500))
        .map_err(internal)?;

    let mut child = Command::new(interpreter);
    child
        .arg(&script_path)
        .args(&request.args)
        .current_dir(directory.path())
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", "/tmp")
        .env("LANG", "C.UTF-8")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = child.spawn().map_err(internal)?;
    let input = serde_json::to_vec(&request.input).map_err(internal)?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| internal("script stdin unavailable"))?;
    stdin.write_all(&input).await.map_err(internal)?;
    drop(stdin);

    let output = timeout(
        Duration::from_secs(request.timeout_seconds),
        child.wait_with_output(),
    )
    .await
    .map_err(|_| error(StatusCode::REQUEST_TIMEOUT, "script timed out"))?
    .map_err(internal)?;
    if output.stdout.len() > MAX_OUTPUT_BYTES || output.stderr.len() > MAX_OUTPUT_BYTES {
        return Err(error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "script output exceeded one MiB",
        ));
    }
    if !output.status.success() {
        let stderr_sha256 = format!("{:x}", Sha256::digest(&output.stderr));
        return Err(error(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("script exited unsuccessfully (stderr sha256: {stderr_sha256})"),
        ));
    }
    let value: Value = serde_json::from_slice(&output.stdout).map_err(|_| {
        error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "script stdout must be one JSON value",
        )
    })?;
    Ok(Json(ExecuteResponse {
        output: value,
        runtime_sha256: (*state.runtime_sha256).clone(),
    }))
}

fn runtime_digest() -> anyhow::Result<String> {
    let mut hasher = Sha256::new();
    for path in [
        std::env::current_exe()?,
        PathBuf::from("/bin/bash"),
        PathBuf::from("/usr/bin/python3"),
    ] {
        hash_file(&mut hasher, &path)?;
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn hash_file(hasher: &mut Sha256, path: &Path) -> anyhow::Result<()> {
    hasher.update(path.to_string_lossy().as_bytes());
    hasher.update(std::fs::read(path)?);
    Ok(())
}

fn internal(cause: impl std::fmt::Display) -> (StatusCode, Json<Value>) {
    error(StatusCode::INTERNAL_SERVER_ERROR, &cause.to_string())
}

fn error(status: StatusCode, message: &str) -> (StatusCode, Json<Value>) {
    (status, Json(json!({"error": message})))
}
