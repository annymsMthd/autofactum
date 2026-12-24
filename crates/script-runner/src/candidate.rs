use super::*;
use axum::extract::{FromRequest, Request};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{fs, io, process::Stdio};
use tokio::io::{AsyncRead, AsyncReadExt};

const BWRAP: &str = "/usr/bin/bwrap";
const PRLIMIT: &str = "/usr/bin/prlimit";
const ADDRESS_SPACE_BYTES: u64 = 256 * 1024 * 1024;
const FILE_SIZE_BYTES: u64 = 32 * 1024 * 1024;
const OPEN_FILES: u64 = 128;
const CPU_SECONDS: u64 = 300;
const REQUEST_DEADLINE: Duration = Duration::from_secs(15);
pub const MAX_CANDIDATE_REQUEST_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_SOURCE_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_SOURCE_FILES: usize = 4096;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceFile {
    path: String,
    content_base64: String,
    executable: bool,
}

impl SourceFile {
    pub fn new(path: String, bytes: &[u8], executable: bool) -> Self {
        Self {
            path,
            content_base64: STANDARD.encode(bytes),
            executable,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateRequest {
    pub machine: String,
    pub script: String,
    pub args: Vec<String>,
    pub input: Value,
    pub timeout_seconds: u64,
    pub source: Vec<SourceFile>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateResponse {
    pub output: Value,
    pub runtime_sha256: String,
    pub source_sha256: String,
}

impl CandidateRequest {
    pub fn source_digest(&self) -> Result<String, serde_json::Error> {
        Ok(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&self.source)?)
        ))
    }
}

pub(super) fn runtime_digest(legacy: &str) -> anyhow::Result<String> {
    anyhow::ensure!(cfg!(target_os = "linux"), "candidate runner requires Linux");
    let mut hash = Sha256::new();
    hash.update(b"autofactum:candidate-runtime:v2\0");
    hash.update(legacy);
    hash_file(&mut hash, Path::new(BWRAP))?;
    hash_file(&mut hash, Path::new(PRLIMIT))?;
    Ok(format!("{:x}", hash.finalize()))
}

type Rejection = (StatusCode, Json<Value>);

fn invalid() -> Rejection {
    error(StatusCode::BAD_REQUEST, "invalid candidate request")
}

fn rejected() -> Rejection {
    error(StatusCode::UNPROCESSABLE_ENTITY, "candidate script failed")
}

pub(super) async fn execute(
    State(state): State<RunnerState>,
    request: Request,
) -> Result<Json<CandidateResponse>, Rejection> {
    if !state
        .candidate_credential
        .as_ref()
        .is_some_and(|credential| credential.authorizes(request.headers()))
    {
        return Err(error(
            StatusCode::UNAUTHORIZED,
            "candidate runner authorization required",
        ));
    }
    let runtime = state
        .candidate_runtime
        .as_ref()
        .ok_or_else(rejected)?
        .clone();
    let permit = state
        .candidate_slot
        .try_acquire_owned()
        .map_err(|_| error(StatusCode::SERVICE_UNAVAILABLE, "candidate runner is busy"))?;
    // Authenticate and reserve the sole slot before buffering the request.
    let Json(request) = timeout(
        REQUEST_DEADLINE,
        Json::<CandidateRequest>::from_request(request, &()),
    )
    .await
    .map_err(|_| error(StatusCode::REQUEST_TIMEOUT, "candidate request timed out"))?
    .map_err(|failure| error(failure.status(), "invalid candidate request"))?;
    // The cleanup and deadline remain active if the HTTP caller disconnects.
    tokio::spawn(async move {
        let _permit = permit;
        execute_isolated(request, &runtime).await
    })
    .await
    .map_err(|_| rejected())?
}

async fn execute_isolated(
    request: CandidateRequest,
    runtime: &str,
) -> Result<Json<CandidateResponse>, Rejection> {
    if request.script.is_empty()
        || request.script.len() > MAX_SCRIPT_BYTES
        || request.args.len() > 128
        || !(1..=3600).contains(&request.timeout_seconds)
        || request.source.len() > MAX_SOURCE_FILES
    {
        return Err(invalid());
    }
    let interpreter = match request.machine.as_str() {
        "script.shell" => "/usr/bin/bash",
        "script.python" => "/usr/bin/python3",
        _ => return Err(invalid()),
    };
    let source_sha256 = request.source_digest().map_err(|_| invalid())?;
    let input = serde_json::to_vec(&request.input).map_err(|_| invalid())?;
    let directory = tempfile::tempdir().map_err(|_| rejected())?;
    let source = directory.path().join("source");
    let script = directory.path().join("script");
    fs::create_dir(&source).map_err(|_| rejected())?;
    fs::write(&script, request.script).map_err(|_| rejected())?;
    let mut source_bytes = 0;
    for file in request.source {
        if file.path.split('/').any(|p| {
            matches!(p, "" | "." | "..") || p.eq_ignore_ascii_case(".git") || p.contains('\0')
        }) {
            return Err(invalid());
        }
        let bytes = STANDARD
            .decode(file.content_base64)
            .map_err(|_| invalid())?;
        source_bytes += bytes.len();
        if source_bytes > MAX_SOURCE_BYTES {
            return Err(invalid());
        }
        let path = source.join(file.path);
        fs::create_dir_all(path.parent().ok_or_else(invalid)?).map_err(|_| invalid())?;
        use std::io::Write;
        let mut target = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|_| invalid())?;
        target.write_all(&bytes).map_err(|_| rejected())?;
        target
            .set_permissions(fs::Permissions::from_mode(if file.executable {
                0o755
            } else {
                0o644
            }))
            .map_err(|_| rejected())?;
    }
    // Hard limits are installed before Bubblewrap or its descendants can run.
    // Aggregate tasks, resident memory, tmpfs and CPU rate require the service
    // cgroup; these inherited per-process limits are not substitutes for it.
    let mut command = Command::new(PRLIMIT);
    command
        .env_clear()
        .args([
            format!("--as={ADDRESS_SPACE_BYTES}:{ADDRESS_SPACE_BYTES}"),
            format!("--fsize={FILE_SIZE_BYTES}:{FILE_SIZE_BYTES}"),
            format!("--nofile={OPEN_FILES}:{OPEN_FILES}"),
            format!("--cpu={CPU_SECONDS}:{CPU_SECONDS}"),
            "--core=0:0".into(),
        ])
        .args([
            "--",
            BWRAP,
            "--unshare-all",
            "--die-with-parent",
            "--as-pid-1",
            "--cap-drop",
            "ALL",
            "--ro-bind",
            "/usr/bin",
            "/usr/bin",
            "--ro-bind",
            "/usr/lib",
            "/usr/lib",
            "--symlink",
            "usr/bin",
            "/bin",
            "--symlink",
            "usr/lib",
            "/lib",
            "--proc",
            "/proc",
            "--dev",
            "/dev",
            "--tmpfs",
            "/tmp",
            "--setenv",
            "PATH",
            "/usr/bin:/bin",
            "--setenv",
            "HOME",
            "/work",
            "--setenv",
            "LANG",
            "C.UTF-8",
            "--setenv",
            "AUTOFACUM_SOURCE_DIR",
            "/source",
            "--setenv",
            "AUTOFACUM_BUILD_DIR",
            "/work",
            "--chdir",
            "/work",
        ]);
    if Path::new("/usr/lib64").is_dir() {
        command.args([
            "--ro-bind",
            "/usr/lib64",
            "/usr/lib64",
            "--symlink",
            "usr/lib64",
            "/lib64",
        ]);
    }
    command
        .arg("--ro-bind")
        .arg(source)
        .arg("/source")
        .arg("--ro-bind")
        .arg(script)
        .arg("/autofactum-script")
        .args(["--tmpfs", "/work"])
        .args(["--", interpreter, "/autofactum-script"])
        .args(request.args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command.spawn().map_err(|_| rejected())?;
    let mut stdin = child.stdin.take().ok_or_else(rejected)?;
    let stdout = child.stdout.take().ok_or_else(rejected)?;
    let stderr = child.stderr.take().ok_or_else(rejected)?;
    let result = timeout(Duration::from_secs(request.timeout_seconds), async {
        tokio::try_join!(
            async move { stdin.write_all(&input).await },
            bounded_read(stdout),
            bounded_read(stderr),
            child.wait(),
        )
    })
    .await;
    let stdout = match result {
        Ok(Ok((_, stdout, _, status))) if status.success() => stdout,
        Ok(Ok(_)) => return Err(rejected()),
        other => {
            let _ = child.kill().await;
            return Err(if other.is_err() {
                error(StatusCode::REQUEST_TIMEOUT, "candidate script timed out")
            } else {
                rejected()
            });
        }
    };
    Ok(Json(CandidateResponse {
        output: serde_json::from_slice(&stdout).map_err(|_| rejected())?,
        runtime_sha256: runtime.into(),
        source_sha256,
    }))
}

async fn bounded_read(stream: impl AsyncRead + Unpin) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    stream
        .take((MAX_OUTPUT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .await?;
    if bytes.len() > MAX_OUTPUT_BYTES {
        return Err(io::Error::other("candidate output exceeded limit"));
    }
    Ok(bytes)
}
