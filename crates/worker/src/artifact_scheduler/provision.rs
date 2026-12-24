//! Worker/operator-only authorization for opt-in candidate Runs.
use super::*;
use crate::review_evidence::{SecretRules, SecretScanner};
use autofactum_storage::RunRecord;
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{ErrorKind, Read},
    os::unix::fs::PermissionsExt,
};

const MAX_GRANT_BYTES: usize = 64 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct GrantFile {
    run_id: RunId,
    run_input_sha256: String,
    blueprint_sha256: String,
    repository: String,
    inspected_base: String,
    local_repository: PathBuf,
    text_paths: BTreeSet<String>,
    secret_patterns: Vec<String>,
}

struct Guard {
    repository: String,
    paths: BTreeSet<String>,
    scanner: SecretRules,
}

impl ArtifactGuard for Guard {
    fn allows_repository(&self, repository: &str) -> bool {
        self.repository == repository
    }

    fn allows_text_path(&self, repository: &str, path: &str) -> bool {
        self.allows_repository(repository) && self.paths.contains(path)
    }

    fn scan_bytes(&self, bytes: &[u8]) -> Result<(), ArtifactError> {
        self.scanner.scan(bytes).map_err(Into::into)
    }
}

pub(crate) struct CandidateProvision {
    grants: PathBuf,
    pub(crate) staging: Arc<ArtifactStagingStore>,
    pub(crate) scratch: PathBuf,
}

fn private_directory(path: &Path) -> Result<PathBuf, HarnessError> {
    let metadata = fs::symlink_metadata(path).map_err(denied)?;
    if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    path.canonicalize().map_err(denied)
}

fn denied<T>(_: T) -> HarnessError {
    HarnessError::ArtifactIntakeDenied
}

fn read_grant(directory: &Path, id: RunId) -> Result<Option<GrantFile>, HarnessError> {
    private_directory(directory)?;
    let path = directory.join(format!("{}.json", id.into_uuid()));
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(denied(error)),
    };
    let private_file =
        |metadata: &fs::Metadata| metadata.is_file() && metadata.permissions().mode() & 0o077 == 0;
    if !private_file(&metadata) {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    // The grant directory is owned by the trusted worker/operator; workflow
    // processes must not be able to modify it or its parents.
    let file = File::open(path).map_err(denied)?;
    if !private_file(&file.metadata().map_err(denied)?) {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let mut body = Vec::new();
    file.take((MAX_GRANT_BYTES + 1) as u64)
        .read_to_end(&mut body)
        .map_err(denied)?;
    if body.len() > MAX_GRANT_BYTES {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    serde_json::from_slice(&body).map(Some).map_err(denied)
}

impl CandidateProvision {
    pub(crate) fn open(root: &Path) -> Result<Self, HarnessError> {
        let root = private_directory(root)?;
        Ok(Self {
            grants: private_directory(&root.join("grants"))?,
            staging: Arc::new(ArtifactStagingStore::open(&root.join("staging")).map_err(denied)?),
            scratch: private_directory(&root.join("scratch"))?,
        })
    }

    pub(crate) async fn grant(
        &self,
        db: &PgRunRepository,
        run: &RunRecord,
        bundle: &WorkflowBundle,
        inspect: bool,
    ) -> Result<Option<(ArtifactTestGrant, [u8; 32])>, HarnessError> {
        let grants = self.grants.clone();
        let id = run.id;
        let Some(file) = tokio::task::spawn_blocking(move || read_grant(&grants, id))
            .await
            .map_err(denied)??
        else {
            return Ok(None);
        };
        let blueprint_sha256 = digest_json(&serde_json::to_value(bundle)?)?;
        let settings = db.load_automation_settings().await?;
        let app = db.load_github_app_connection().await?;
        let matches_settings = settings.is_some_and(|settings| {
            settings.target_repository == file.repository
                && settings.workflow_repository == bundle.source.repository
                && settings.workflow_path == bundle.source.path
        });
        let installed = app.is_some_and(|app| {
            app.installation_id.is_some() && app.repositories.contains(&file.repository)
        });
        let valid_base = file.inspected_base.len() == 40
            && file
                .inspected_base
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
        if file.run_id != id
            || parse_digest(&file.run_input_sha256).map_err(denied)? != run.input_sha256
            || digest_json(&run.input)? != run.input_sha256
            || parse_digest(&file.blueprint_sha256).map_err(denied)? != blueprint_sha256
            || run.input["repository"].as_str() != Some(file.repository.as_str())
            || !matches_settings
            || !installed
            || !valid_base
            || file.text_paths.is_empty()
            || !file.local_repository.is_absolute()
        {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        tokio::task::spawn_blocking(move || {
            let binding = digest_json(&json!({"purpose": "candidate-producer/v1", "grant": file}))?;
            let local_repository = file.local_repository.canonicalize().map_err(denied)?;
            if local_repository != file.local_repository || !local_repository.is_dir() {
                return Err(HarnessError::ArtifactIntakeDenied);
            }
            let rules = file
                .secret_patterns
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>();
            let scanner = SecretRules::compile(&rules).map_err(denied)?;
            if inspect {
                inspect_source(&local_repository, &file.inspected_base).map_err(denied)?;
            } else {
                check_source(&local_repository, &file.inspected_base).map_err(denied)?;
            }
            Ok(Some((
                ArtifactTestGrant {
                    run_id: id,
                    blueprint_sha256,
                    repository: file.repository.clone(),
                    inspected_base: file.inspected_base,
                    local_repository,
                    guard: Arc::new(Guard {
                        repository: file.repository,
                        paths: file.text_paths,
                        scanner,
                    }),
                },
                binding,
            )))
        })
        .await
        .map_err(denied)?
    }
}
