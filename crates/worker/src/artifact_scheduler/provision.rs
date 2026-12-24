//! Worker/operator-only authorization for opt-in candidate Runs.
use super::*;
use crate::{
    artifact_staging::ReviewEvidenceStore,
    review_evidence::{ReviewEvidenceGuard, SecretRules, SecretScanner, Tesseract},
};
use autofactum_storage::RunRecord;
use autofactum_workflow_schema::{
    PreparedImplementationArtifact, ReviewArtifact, validate_captured_review_image,
};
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
    #[serde(default)]
    profile: CandidateProfileIdentity,
    run_input_sha256: String,
    blueprint_sha256: String,
    repository: String,
    inspected_base: String,
    local_repository: PathBuf,
    text_paths: BTreeSet<String>,
    secret_patterns: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    review_artifact_names: BTreeSet<String>,
}

struct Guard {
    repository: String,
    paths: BTreeSet<String>,
    scanner: Arc<SecretRules>,
    evidence_names: BTreeSet<String>,
}

impl ArtifactGuard for Guard {
    fn allows_repository(&self, repository: &str) -> bool {
        self.repository == repository
    }

    fn allows_text_path(&self, repository: &str, path: &str) -> bool {
        self.allows_repository(repository) && self.paths.contains(path)
    }

    fn allows_review_artifact(&self, repository: &str, name: &str) -> bool {
        self.allows_repository(repository) && self.evidence_names.contains(name)
    }

    fn scan_bytes(&self, bytes: &[u8]) -> Result<(), ArtifactError> {
        self.scanner.scan(bytes).map_err(Into::into)
    }
}

pub(crate) struct CandidateProvision {
    root: PathBuf,
    grants: PathBuf,
    evidence: Option<Arc<PrivateEvidence>>,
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

fn read_private<T: serde::de::DeserializeOwned>(
    directory: &Path,
    id: RunId,
    max_bytes: usize,
) -> Result<Option<T>, HarnessError> {
    if private_directory(directory)? != directory {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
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
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut body)
        .map_err(denied)?;
    if body.len() > max_bytes {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    serde_json::from_slice(&body).map(Some).map_err(denied)
}

#[derive(Clone)]
pub(super) struct SourceGrantBinding {
    directory: PathBuf,
    run_id: RunId,
    digest: [u8; 32],
}

impl SourceGrantBinding {
    pub(super) fn verify(&self) -> Result<(), HarnessError> {
        let file = read_private::<GrantFile>(&self.directory, self.run_id, MAX_GRANT_BYTES)?
            .ok_or(HarnessError::ArtifactIntakeDenied)?;
        if producer_binding(&file)? != self.digest {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        Ok(())
    }
}

fn producer_binding(file: &GrantFile) -> Result<[u8; 32], HarnessError> {
    digest_json(&json!({"purpose": "candidate-producer/v2", "grant": file}))
}

impl CandidateProvision {
    pub(crate) fn open(root: &Path) -> Result<Self, HarnessError> {
        let root = private_directory(root)?;
        Ok(Self {
            grants: private_directory(&root.join("grants"))?,
            staging: Arc::new(ArtifactStagingStore::open(&root.join("staging")).map_err(denied)?),
            scratch: private_directory(&root.join("scratch"))?,
            root,
            evidence: None,
        })
    }

    pub(super) fn source_grant_binding(
        &self,
        run_id: RunId,
        digest: [u8; 32],
    ) -> SourceGrantBinding {
        SourceGrantBinding {
            directory: self.grants.clone(),
            run_id,
            digest,
        }
    }

    pub(crate) fn configure_evidence(
        &mut self,
        root: &Path,
        executable: PathBuf,
        trained_data: PathBuf,
    ) -> Result<(), HarnessError> {
        let supplied = root;
        let root = private_directory(root)?;
        if root != supplied || overlaps(&root, &self.root) {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        // Both children must be canonical and outside all Git worktrees.
        let intake = private_directory(&root.join("intake"))?;
        let published = private_directory(&root.join("published"))?;
        let store = ReviewEvidenceStore::open(&published).map_err(denied)?;
        if intake != root.join("intake") || published != root.join("published") {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        self.evidence = Some(Arc::new(PrivateEvidence {
            intake,
            root,
            store,
            ocr: Tesseract::new(executable, trained_data).map_err(denied)?,
        }));
        Ok(())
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
        let Some(file) = tokio::task::spawn_blocking(move || {
            read_private::<GrantFile>(&grants, id, MAX_GRANT_BYTES)
        })
        .await
        .map_err(denied)??
        else {
            return Ok(None);
        };
        if !file.profile.is_admitted() {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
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
        let evidence = self.evidence.clone();
        tokio::task::spawn_blocking(move || {
            let binding = producer_binding(&file)?;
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
            let scanner = Arc::new(scanner);
            let guard = Arc::new(Guard {
                repository: file.repository.clone(),
                paths: file.text_paths,
                evidence_names: file.review_artifact_names,
                scanner: scanner.clone(),
            });
            let evidence = if guard.evidence_names.is_empty() {
                None
            } else {
                let private = evidence.ok_or(HarnessError::ArtifactIntakeDenied)?;
                if overlaps(&private.root, &local_repository)
                    || guard.evidence_names.len() > ArtifactPolicy::default().max_review_artifacts
                {
                    return Err(HarnessError::ArtifactIntakeDenied);
                }
                Some(Arc::new(EvidenceGrant {
                    private,
                    guard: guard.clone(),
                    scanner,
                }))
            };
            if inspect {
                inspect_source(&local_repository, &file.inspected_base).map_err(denied)?;
            } else {
                check_source(&local_repository, &file.inspected_base).map_err(denied)?;
            }
            Ok(Some((
                ArtifactTestGrant {
                    run_id: id,
                    profile: file.profile,
                    blueprint_sha256,
                    repository: file.repository.clone(),
                    inspected_base: file.inspected_base,
                    local_repository,
                    guard,
                    evidence,
                },
                binding,
            )))
        })
        .await
        .map_err(denied)?
    }
}

fn overlaps(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

struct PrivateEvidence {
    root: PathBuf,
    intake: PathBuf,
    store: ReviewEvidenceStore,
    ocr: Tesseract,
}

pub(super) struct EvidenceGrant {
    private: Arc<PrivateEvidence>,
    guard: Arc<Guard>,
    scanner: Arc<SecretRules>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct EvidenceIntake {
    version: u32,
    run_id: RunId,
    implementation_node: String,
    implementation_output_sha256: String,
    review_artifacts: Vec<ReviewArtifact>,
}

impl EvidenceGrant {
    pub(super) fn store(&self) -> &ReviewEvidenceStore {
        &self.private.store
    }

    pub(super) fn allows_offline_screen(&self, slot: &Path) -> bool {
        !overlaps(slot, &self.private.root)
            && self.guard.evidence_names.len() == 1
            && self
                .guard
                .evidence_names
                .contains(crate::offline_docker::SCREENSHOT_NAME)
    }

    pub(super) fn scan_offline_screen(&self, png: &[u8]) -> Result<(), ArtifactError> {
        let guard = ReviewEvidenceGuard::new(&*self.guard, &*self.scanner, &self.private.ocr);
        validate_captured_review_image(
            &self.guard.repository,
            crate::offline_docker::SCREENSHOT_NAME,
            "image/png",
            png,
            &ArtifactPolicy::default(),
            &guard,
        )
    }

    pub(super) fn prepare(
        &self,
        run_id: RunId,
        producer: &str,
        output_sha256: [u8; 32],
        mut artifact: ImplementationArtifact,
        base: &InspectedArtifactBase<'_>,
    ) -> Result<PreparedImplementationArtifact, HarnessError> {
        let intake: EvidenceIntake =
            read_private(&self.private.intake, run_id, MAX_MANIFEST_BYTES)?
                .ok_or(HarnessError::ArtifactIntakeDenied)?;
        if intake.version != 1
            || intake.run_id != run_id
            || intake.implementation_node != producer
            || parse_digest(&intake.implementation_output_sha256).map_err(denied)? != output_sha256
        {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        let names = intake
            .review_artifacts
            .iter()
            .map(|image| image.name.clone())
            .collect::<BTreeSet<_>>();
        if names != self.guard.evidence_names || names.len() != intake.review_artifacts.len() {
            return Err(ArtifactError::PolicyDenied.into());
        }
        artifact.review_artifacts = intake.review_artifacts;
        let guard = ReviewEvidenceGuard::new(&*self.guard, &*self.scanner, &self.private.ocr);
        Ok(prepare_implementation_artifact(
            &artifact,
            base,
            &ArtifactPolicy::default(),
            &guard,
        )?)
    }
}
