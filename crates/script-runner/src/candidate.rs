use super::*;
use axum::extract::{FromRequest, Request};
use base64::{Engine, engine::general_purpose::STANDARD};
use std::{fs, io, process::Stdio};
use tokio::io::{AsyncRead, AsyncReadExt};

pub(super) const BWRAP: &str = "/usr/bin/bwrap";
pub(super) const PRLIMIT: &str = "/usr/bin/prlimit";
pub(super) const ADDRESS_SPACE_BYTES: u64 = 256 * 1024 * 1024;
pub(super) const FILE_SIZE_BYTES: u64 = 32 * 1024 * 1024;
pub(super) const OPEN_FILES: u64 = 128;
pub(super) const CPU_SECONDS: u64 = 300;
pub(super) const REQUEST_DEADLINE: Duration = Duration::from_secs(15);
pub(super) const MAX_TIMEOUT_SECONDS: u64 = 3600;
pub(super) const MAX_ARGS: usize = 128;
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
    #[serde(
        default,
        deserialize_with = "explicit_profile",
        skip_serializing_if = "Option::is_none"
    )]
    pub profile: Option<CandidateProfileIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<CandidateRequestBinding>,
    pub machine: String,
    pub script: String,
    pub args: Vec<String>,
    pub input: Value,
    pub timeout_seconds: u64,
    pub source: Vec<SourceFile>,
}

fn explicit_profile<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<CandidateProfileIdentity>, D::Error> {
    CandidateProfileIdentity::deserialize(deserializer).map(Some)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateRequestBinding {
    pub candidate_sha256: String,
    pub runtime_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateRunnerIdentity {
    pub profile: CandidateProfileIdentity,
    pub runtime_sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateResponse {
    pub profile: CandidateProfileIdentity,
    pub request_sha256: String,
    pub output: Value,
    pub runtime_sha256: String,
    pub source_sha256: String,
}

impl CandidateRequest {
    pub fn digest(&self) -> Result<String, serde_json::Error> {
        profiles::sha256_json(self)
    }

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
    hash.update(b"autofactum:candidate-runtime:v3\0");
    hash.update(legacy);
    // The legacy digest includes the running executable at startup. Rehash
    // the candidate's actual tool paths for every identity/launch, so a tool
    // replacement cannot make an old receipt current on a long-lived runner.
    for path in [BWRAP, PRLIMIT, "/usr/bin/bash", "/usr/bin/python3"] {
        hash_file(&mut hash, Path::new(path))?;
    }
    Ok(format!("{:x}", hash.finalize()))
}

type Rejection = (StatusCode, Json<Value>);

fn invalid() -> Rejection {
    error(StatusCode::BAD_REQUEST, "invalid candidate request")
}

fn rejected() -> Rejection {
    error(StatusCode::UNPROCESSABLE_ENTITY, "candidate script failed")
}

fn authorize(state: &RunnerState, headers: &axum::http::HeaderMap) -> Result<(), Rejection> {
    if !state
        .candidate_credential
        .as_ref()
        .is_some_and(|credential| credential.authorizes(headers))
    {
        return Err(error(
            StatusCode::UNAUTHORIZED,
            "candidate runner authorization required",
        ));
    }
    Ok(())
}

async fn current_runtime(startup: Arc<String>) -> Result<String, Rejection> {
    tokio::task::spawn_blocking(move || runtime_digest(&startup))
        .await
        .map_err(|_| rejected())?
        .map_err(|_| rejected())
}

pub(super) async fn identity(
    State(state): State<RunnerState>,
    headers: axum::http::HeaderMap,
) -> Result<Json<CandidateRunnerIdentity>, Rejection> {
    authorize(&state, &headers)?;
    Ok(Json(CandidateRunnerIdentity {
        profile: CandidateProfileIdentity::default(),
        runtime_sha256: current_runtime(state.runtime_sha256).await?,
    }))
}

pub(super) async fn execute(
    State(state): State<RunnerState>,
    request: Request,
) -> Result<Json<CandidateResponse>, Rejection> {
    authorize(&state, request.headers())?;
    let startup = state.runtime_sha256;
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
    let runtime = current_runtime(startup).await?;
    admit(&request, &runtime)?;
    // The cleanup and deadline remain active if the HTTP caller disconnects.
    tokio::spawn(async move {
        let _permit = permit;
        execute_isolated(request, &runtime).await
    })
    .await
    .map_err(|_| rejected())?
}

fn admit(request: &CandidateRequest, runtime: &str) -> Result<(), Rejection> {
    if request.profile.is_some() != request.binding.is_some()
        || request
            .profile
            .as_ref()
            .is_some_and(|profile| !profile.is_admitted())
        || request.binding.as_ref().is_some_and(|binding| {
            binding.runtime_sha256 != runtime
                || binding.candidate_sha256.len() != 64
                || !binding
                    .candidate_sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        })
    {
        return Err(invalid());
    }
    Ok(())
}

async fn execute_isolated(
    request: CandidateRequest,
    runtime: &str,
) -> Result<Json<CandidateResponse>, Rejection> {
    if request.script.is_empty()
        || request.script.len() > MAX_SCRIPT_BYTES
        || request.args.len() > MAX_ARGS
        || !(1..=MAX_TIMEOUT_SECONDS).contains(&request.timeout_seconds)
        || request.source.len() > MAX_SOURCE_FILES
    {
        return Err(invalid());
    }
    let interpreter = match request.machine.as_str() {
        "script.shell" => "/usr/bin/bash",
        "script.python" => "/usr/bin/python3",
        _ => return Err(invalid()),
    };
    let request_sha256 = request.digest().map_err(|_| invalid())?;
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
        profile: request.profile.unwrap_or_default(),
        request_sha256,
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

#[cfg(test)]
mod admission_tests {
    use super::*;

    #[test]
    fn only_exact_and_available_profile_can_be_admitted() {
        let runtime = "a".repeat(64);
        let legacy = json!({
            "machine": "script.shell", "script": "printf true", "args": [],
            "timeout_seconds": 2, "input": null, "source": []
        });
        let parse = |json| serde_json::from_value::<CandidateRequest>(json);
        assert!(admit(&parse(legacy.clone()).unwrap(), &runtime).is_ok());
        let mut payload = legacy;
        payload["profile"] = json!(CandidateProfile::Lightweight.identity());
        assert!(admit(&parse(payload.clone()).unwrap(), &runtime).is_err());
        payload["binding"] = json!({
            "candidate_sha256": "b".repeat(64),
            "runtime_sha256": runtime,
        });
        let exact = parse(payload.clone()).unwrap();
        assert!(admit(&exact, &runtime).is_ok());
        assert!(admit(&exact, &"c".repeat(64)).is_err());
        for profile in [CandidateProfile::Build, CandidateProfile::Browser] {
            let mut unavailable = payload.clone();
            unavailable["profile"] = json!(profile.identity());
            assert!(admit(&parse(unavailable).unwrap(), &runtime).is_err());
        }
        for (key, value) in [
            ("version", json!(2)),
            ("policySha256", json!("0".repeat(64))),
        ] {
            let mut drifted = payload.clone();
            drifted["profile"][key] = value;
            assert!(admit(&parse(drifted).unwrap(), &runtime).is_err());
        }
        for (key, value) in [("name", json!("unknown")), ("memoryBytes", json!(512))] {
            let mut forged = payload.clone();
            forged["profile"][key] = value;
            assert!(parse(forged).is_err());
        }
        let mut binding_only = payload.clone();
        binding_only.as_object_mut().unwrap().remove("profile");
        assert!(admit(&parse(binding_only).unwrap(), &runtime).is_err());
        let mut changed = payload.clone();
        changed["script"] = json!("printf false");
        assert_ne!(
            parse(changed).unwrap().digest().unwrap(),
            exact.digest().unwrap()
        );
        payload["profile"] = Value::Null;
        assert!(parse(payload).is_err());
    }
}
