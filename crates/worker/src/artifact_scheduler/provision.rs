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
use base64::{Engine, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{ErrorKind, Read},
    os::unix::fs::PermissionsExt,
};

const MAX_GRANT_BYTES: usize = 64 * 1024;
pub(super) const CREATE_PAIR_PATHS: [&str; 2] = [
    "crates/storage/tests/fixtures/receipt_shape.sql",
    "crates/storage/tests/receipt_shape.rs",
];

fn valid_litellm_paths(producer: Option<&str>, paths: &BTreeSet<String>) -> bool {
    match producer {
        None => true,
        Some("v1") => paths.len() == 1,
        Some("create-pair-v1") => {
            paths.len() == CREATE_PAIR_PATHS.len()
                && CREATE_PAIR_PATHS.iter().all(|path| paths.contains(*path))
        }
        Some(_) => false,
    }
}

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    validation: Option<super::validation_scope::Capability>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    allow_litellm: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    review_artifact_names: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    allow_docker_review_handoff: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    docker_review: Option<DockerReviewGrant>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct DockerReviewGrant {
    pub(super) slot: PathBuf,
    pub(super) grant_id: Uuid,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(crate) struct IsolatedValidationGrant {
    pub(super) slot: PathBuf,
    pub(super) grant_id: Uuid,
    pub(super) readiness: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct IsolatedValidationReadiness {
    version: u32,
    run_id: RunId,
    grant_id: Uuid,
    assets_sha256: String,
}

impl IsolatedValidationGrant {
    pub(crate) fn ready_for_producer(&self, run_id: RunId) -> bool {
        let readiness = read_private_path::<IsolatedValidationReadiness>(&self.readiness);
        // The receipt is written by the trusted coordinator only after its real
        // mixed preflight has inspected every pinned runtime asset.
        readiness.is_ok_and(|receipt| {
            receipt.version == 1
                && receipt.run_id == run_id
                && receipt.grant_id == self.grant_id
                && receipt.assets_sha256
                    == crate::offline_docker::rust_sql_validator_assets_sha256()
        }) && crate::offline_docker::OfflineDockerScheduler::open(&self.slot).is_ok()
            && fs::symlink_metadata(&self.slot)
                .is_ok_and(|meta| meta.permissions().mode() & 0o700 == 0o700)
            && fs::read_dir(&self.slot).is_ok_and(|mut entries| entries.next().is_none())
    }
}

fn read_private_path<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, HarnessError> {
    let parent = path.parent().ok_or(HarnessError::ArtifactIntakeDenied)?;
    if private_directory(parent)? != parent || path.parent() != Some(parent) {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let metadata = fs::symlink_metadata(path).map_err(denied)?;
    if !metadata.is_file() || metadata.permissions().mode() & 0o077 != 0 {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    let mut body = Vec::new();
    File::open(path)
        .map_err(denied)?
        .take((MAX_GRANT_BYTES + 1) as u64)
        .read_to_end(&mut body)
        .map_err(denied)?;
    if body.len() > MAX_GRANT_BYTES {
        return Err(HarnessError::ArtifactIntakeDenied);
    }
    serde_json::from_slice(&body).map_err(denied)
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
    pub(super) fn digest(&self) -> [u8; 32] {
        self.digest
    }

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

    pub(super) fn overlaps_root(&self, path: &Path) -> bool {
        overlaps(&self.root, path)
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

    pub(crate) fn isolated_validation(
        &self,
        run_id: RunId,
        local_repository: &Path,
    ) -> Result<Option<IsolatedValidationGrant>, HarnessError> {
        let directory = self.root.join("validations");
        if !directory.exists() {
            return Ok(None);
        }
        let directory = private_directory(&directory)?;
        let validation =
            read_private::<IsolatedValidationGrant>(&directory, run_id, MAX_GRANT_BYTES)?;
        if validation.as_ref().is_some_and(|offline| {
            offline.grant_id.is_nil()
                || !offline.slot.is_absolute()
                || self.overlaps_root(&offline.slot)
                || overlaps(&offline.slot, local_repository)
                || !offline.readiness.is_absolute()
                || self.overlaps_root(&offline.readiness)
                || overlaps(&offline.readiness, local_repository)
                || overlaps(&offline.readiness, &offline.slot)
        }) {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        Ok(validation)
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
        let read_grants = grants.clone();
        let Some(file) = tokio::task::spawn_blocking(move || {
            read_private::<GrantFile>(&read_grants, id, MAX_GRANT_BYTES)
        })
        .await
        .map_err(denied)??
        else {
            return Ok(None);
        };
        let producer = bundle
            .workflow
            .metadata
            .annotations
            .get(LITELLM_PRODUCER_ANNOTATION)
            .map(String::as_str);
        let marked = producer.is_some();
        let valid_paths = valid_litellm_paths(producer, &file.text_paths);
        let docker_validation = file.docker_review.is_some() || isolated_docker_workflow(bundle);
        let validation = file.validation.unwrap_or_else(|| {
            super::validation_scope::Capability::default_grant(bundle, docker_validation)
        });
        let validation_mismatch = !validation.preflight(
            bundle,
            docker_validation,
            &file.profile,
            file.text_paths.iter().map(String::as_str),
        );
        if file.allow_litellm != marked
            || !valid_paths
            || docker_review_workflow(bundle) != file.docker_review.is_some()
            || file.docker_review.as_ref().is_some_and(|docker| {
                docker.grant_id.is_nil()
                    || !docker.slot.is_absolute()
                    || self.overlaps_root(&docker.slot)
                    || overlaps(&docker.slot, &file.local_repository)
                    || file.allow_docker_review_handoff
                    || file.review_artifact_names.len() != 1
                    || !file
                        .review_artifact_names
                        .contains(crate::offline_docker::SCREENSHOT_NAME)
            })
        {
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
            || (file.allow_docker_review_handoff
                && (file.review_artifact_names.len() != 1
                    || !file
                        .review_artifact_names
                        .contains(crate::offline_docker::SCREENSHOT_NAME)))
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
            let litellm_paths = if marked {
                file.text_paths.iter().cloned().collect()
            } else {
                Vec::new()
            };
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
                    allow_docker_review_handoff: file.allow_docker_review_handoff,
                    binding: SourceGrantBinding {
                        directory: grants,
                        run_id: id,
                        digest: binding,
                    },
                }))
            };
            // The direct producer inspects the pinned source after its exclusive
            // claim, so rejection is recorded as that attempt's durable failure.
            match (inspect, marked) {
                (true, false) => {
                    inspect_source(&local_repository, &file.inspected_base).map_err(denied)?;
                }
                (false, _) => {
                    check_source(&local_repository, &file.inspected_base).map_err(denied)?;
                }
                (true, true) if validation_mismatch => {
                    check_source(&local_repository, &file.inspected_base).map_err(denied)?;
                }
                (true, true) => {}
            }
            if validation_mismatch {
                return Err(HarnessError::ValidationCapabilityMismatch);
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
                    docker_review: file.docker_review,
                    litellm_paths,
                    validation,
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
    binding: SourceGrantBinding,
    allow_docker_review_handoff: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct EvidenceIntake {
    version: u32,
    run_id: RunId,
    implementation_node: String,
    implementation_output_sha256: String,
    #[serde(default)]
    review_artifacts: Vec<ReviewArtifact>,
    #[serde(default)]
    docker_handoff: Option<DockerHandoff>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct DockerHandoff {
    source_run_id: RunId,
    source_candidate_root: PathBuf,
    source_slot: PathBuf,
    source_docker_grant_id: uuid::Uuid,
    source_grant_binding_sha256: String,
    source_test_receipt_sha256: String,
    destination_grant_binding_sha256: String,
    repository: String,
    base_sha: String,
    tree_sha: String,
    screenshot_sha256: String,
}

pub(crate) struct LinkedEvidence {
    handoff: DockerHandoff,
    producer: String,
    output: [u8; 32],
}

impl LinkedEvidence {
    pub(super) fn digest(&self) -> Result<[u8; 32], HarnessError> {
        digest_json(&json!({"purpose": "docker-review-handoff/v1", "handoff": self.handoff}))
    }

    pub(super) fn verify_tree(
        &self,
        candidate: &VerifiedCandidate,
        base: &str,
    ) -> Result<(), HarnessError> {
        if candidate.receipt().tree_sha() != self.handoff.tree_sha || base != self.handoff.base_sha
        {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        Ok(())
    }
}

impl EvidenceGrant {
    pub(super) fn store(&self) -> &ReviewEvidenceStore {
        &self.private.store
    }

    pub(super) fn allows_offline_capture(&self, slot: &Path) -> bool {
        !self.allow_docker_review_handoff && self.allows_offline_screen(slot)
    }

    fn allows_offline_screen(&self, slot: &Path) -> bool {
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

    fn intake(
        &self,
        run_id: RunId,
        producer: &str,
        output: [u8; 32],
    ) -> Result<EvidenceIntake, HarnessError> {
        let intake: EvidenceIntake =
            read_private(&self.private.intake, run_id, MAX_MANIFEST_BYTES)?
                .ok_or(HarnessError::ArtifactIntakeDenied)?;
        if intake.run_id != run_id
            || intake.implementation_node != producer
            || parse_digest(&intake.implementation_output_sha256).map_err(denied)? != output
            || !match (intake.version, &intake.docker_handoff) {
                (1, None) => !self.allow_docker_review_handoff,
                (2, Some(_)) => {
                    self.allow_docker_review_handoff && intake.review_artifacts.is_empty()
                }
                _ => false,
            }
        {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        Ok(intake)
    }

    pub(super) async fn load(
        &self,
        db: &PgRunRepository,
        run_id: RunId,
        producer: &str,
        output: [u8; 32],
    ) -> Result<(Vec<ReviewArtifact>, Option<LinkedEvidence>), HarnessError> {
        let intake = self.intake(run_id, producer, output)?;
        let Some(handoff) = intake.docker_handoff else {
            return Ok((intake.review_artifacts, None));
        };
        let link = LinkedEvidence {
            handoff,
            producer: producer.to_owned(),
            output,
        };
        let bytes = self.verify_link(db, &link).await?;
        let image = ReviewArtifact {
            name: crate::offline_docker::SCREENSHOT_NAME.into(),
            media_type: "image/png".into(),
            sha256: link.handoff.screenshot_sha256.clone(),
            size_bytes: bytes.len(),
            content_base64: STANDARD.encode(bytes),
        };
        Ok((vec![image], Some(link)))
    }

    pub(super) async fn verify_link(
        &self,
        db: &PgRunRepository,
        link: &LinkedEvidence,
    ) -> Result<Vec<u8>, HarnessError> {
        let h = &link.handoff;
        let id = self.binding.run_id;
        let verify_destination = || -> Result<(), HarnessError> {
            self.binding.verify()?;
            if self
                .intake(id, &link.producer, link.output)?
                .docker_handoff
                .as_ref()
                != Some(h)
            {
                return Err(HarnessError::ArtifactIntakeDenied);
            }
            Ok(())
        };
        verify_destination()?;
        if h.source_run_id == id
            || !self.allows_offline_screen(&h.source_slot)
            || h.repository != self.guard.repository
            || h.source_candidate_root.is_relative()
            || h.source_slot.is_relative()
            || parse_digest(&h.destination_grant_binding_sha256).map_err(denied)?
                != self.binding.digest()
        {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        let mut source = CandidateProvision::open(&h.source_candidate_root)?;
        if source.root != h.source_candidate_root
            || overlaps(&source.root, &self.private.root)
            || overlaps(
                &h.source_slot,
                self.binding
                    .directory
                    .parent()
                    .ok_or(HarnessError::ArtifactIntakeDenied)?,
            )
        {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        source.evidence = Some(self.private.clone());
        let capture = offline::reconcile_with_provision(
            db,
            &source,
            h.source_run_id,
            &h.source_slot,
            h.source_docker_grant_id,
            crate::offline_docker::OfflineDockerProfile::BrowserEvidence,
            true,
        )
        .await?
        .capture
        .ok_or(HarnessError::ArtifactIntakeDenied)?;
        if capture.repository != h.repository
            || capture.base != h.base_sha
            || capture.tree != h.tree_sha
            || capture.output != link.output
            || capture.grant_binding
                != parse_digest(&h.source_grant_binding_sha256).map_err(denied)?
            || capture.receipt_digest
                != parse_digest(&h.source_test_receipt_sha256).map_err(denied)?
            || format!("{:x}", Sha256::digest(&capture.bytes)) != h.screenshot_sha256
        {
            return Err(HarnessError::ArtifactIntakeDenied);
        }
        verify_destination()?;
        Ok(capture.bytes)
    }

    pub(super) fn prepare(
        &self,
        images: Vec<ReviewArtifact>,
        mut artifact: ImplementationArtifact,
        base: &InspectedArtifactBase<'_>,
    ) -> Result<PreparedImplementationArtifact, HarnessError> {
        let names = images
            .iter()
            .map(|image| image.name.clone())
            .collect::<BTreeSet<_>>();
        if names != self.guard.evidence_names || names.len() != images.len() {
            return Err(ArtifactError::PolicyDenied.into());
        }
        artifact.review_artifacts = images;
        let guard = ReviewEvidenceGuard::new(&*self.guard, &*self.scanner, &self.private.ocr);
        Ok(prepare_implementation_artifact(
            &artifact,
            base,
            &ArtifactPolicy::default(),
            &guard,
        )?)
    }
}

#[cfg(test)]
mod create_pair_tests {
    use super::*;

    fn paths(values: &[&str]) -> BTreeSet<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn create_pair_requires_the_exact_new_rust_sql_paths() {
        assert!(valid_litellm_paths(
            Some("create-pair-v1"),
            &paths(&CREATE_PAIR_PATHS)
        ));
        assert!(!valid_litellm_paths(
            Some("create-pair-v1"),
            &paths(&CREATE_PAIR_PATHS[..1])
        ));
        assert!(!valid_litellm_paths(
            Some("create-pair-v1"),
            &paths(&[CREATE_PAIR_PATHS[0], "crates/storage/tests/other.rs"]),
        ));
        assert!(!valid_litellm_paths(
            Some("create-pair-v1"),
            &paths(&[CREATE_PAIR_PATHS[0], CREATE_PAIR_PATHS[1], "extra.rs"]),
        ));
    }

    #[test]
    fn v1_remains_single_path_and_unknown_modes_fail_closed() {
        assert!(valid_litellm_paths(
            Some("v1"),
            &paths(&["frontend/fixture.txt"])
        ));
        assert!(!valid_litellm_paths(Some("v1"), &paths(&CREATE_PAIR_PATHS)));
        assert!(!valid_litellm_paths(
            Some("create-pair-v2"),
            &paths(&CREATE_PAIR_PATHS)
        ));
    }
}
