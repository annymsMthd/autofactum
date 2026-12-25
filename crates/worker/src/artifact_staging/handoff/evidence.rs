//! Private local attachments for reconciled PRs, not a public object service.

use super::*;
use crate::review_evidence::{ReviewEvidenceGuard, SecretScanner, VisibleTextReader};
use autofactum_workflow_schema::{ArtifactError, ArtifactGuard, ArtifactPolicy};
use std::{
    io::Read,
    time::{Duration, SystemTime},
};

const MAX_RECORD_BYTES: usize = 128 * 1024;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum EvidenceError {
    #[error(transparent)]
    Handoff(#[from] HandoffError),
    #[error(transparent)]
    Validation(#[from] ArtifactError),
    #[error("review evidence access denied")]
    Denied,
    #[error("review evidence is not available for this lineage")]
    NotFound,
    #[error("review evidence lineage or content did not verify")]
    Mismatch,
    #[error("private review evidence store is unavailable")]
    Store,
}

/// Implement using current server-side Run permissions for the authenticated
/// requester. Neither PR visibility nor knowledge of a digest grants access.
pub trait EvidenceAccess {
    fn can_read_run(&self, run_id: RunId, repository: &str) -> bool;
}

/// Exact PR revision, not a URL or an approval.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewPr {
    pub number: u64,
    pub head_sha: String,
}

pub struct ReviewEvidence {
    pub name: String,
    pub media_type: String,
    pub sha256: [u8; 32],
    pub bytes: Vec<u8>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Image {
    name: String,
    media_type: String,
    sha256: [u8; 32],
    size: usize,
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    version: u32,
    action_sha256: [u8; 32],
    test: CandidateTestReceipt,
    pr_node: String,
    pr: ReviewPr,
    images: Vec<Image>,
}

fn images(prepared: &PreparedImplementationArtifact) -> Vec<Image> {
    prepared
        .review_artifacts()
        .iter()
        .map(|item| Image {
            name: item.name().into(),
            media_type: item.media_type().into(),
            sha256: *item.sha256(),
            size: item.bytes().len(),
        })
        .collect()
}

fn image_digest(images: &[Image]) -> Option<[u8; 32]> {
    if images.is_empty() {
        return None;
    }
    let mut digest = Sha256::new();
    digest.update(b"autofactum:review-evidence:v1\0");
    digest.update(serde_json::to_vec(images).expect("evidence descriptors are serializable"));
    Some(digest.finalize().into())
}

// Docker review deliberately keeps attachments out of the tested text batch.
fn matches_test_evidence(test: &CandidateTestReceipt, images: &[Image]) -> bool {
    match &test.docker_review {
        Some(binding) => {
            test.candidate.evidence_sha256.is_none()
                && matches!(images, [image]
                    if image.name == crate::offline_docker::SCREENSHOT_NAME
                        && image.media_type == "image/png"
                        && image.sha256 == binding.screenshot_sha256)
        }
        None => !images.is_empty() && image_digest(images) == test.candidate.evidence_sha256,
    }
}

pub(in crate::artifact_staging) fn evidence_digest(
    prepared: &PreparedImplementationArtifact,
) -> Option<[u8; 32]> {
    image_digest(&images(prepared))
}

/// Use a separate pre-created, service-account-only directory (0700) on
/// durable local storage, outside repositories, staging and runner mounts.
pub struct ReviewEvidenceStore {
    root: PathBuf,
}

impl ReviewEvidenceStore {
    pub fn open(root: &Path) -> Result<Self, EvidenceError> {
        check_dir(root)?;
        let root = io_result(root.canonicalize())?;
        if root
            .ancestors()
            .any(|dir| !matches!(fs::symlink_metadata(dir.join(".git")), Err(error) if error.kind() == io::ErrorKind::NotFound))
        {
            return Err(EvidenceError::Store);
        }
        Ok(Self { root })
    }

    /// Validate the exact batch under the worker's concrete image guard before
    /// touching the provider. Store only a successfully reconciled PR, and
    /// recover a failed write by replaying the same approved action and batch.
    pub async fn submit_pull_request(
        &self,
        candidate: &VerifiedCandidate,
        action: &ArtifactPullRequest,
        approved_digest: &[u8; 32],
        provider: &impl ArtifactPrProvider,
        prepared: &PreparedImplementationArtifact,
        guard: &ReviewEvidenceGuard<
            '_,
            impl ArtifactGuard,
            impl SecretScanner,
            impl VisibleTextReader,
        >,
    ) -> Result<GithubPullRequestResult, EvidenceError> {
        let descriptors = self.verify_submission(candidate, action, approved_digest, prepared)?;
        if !guard.allows_repository(prepared.repository()) {
            return Err(ArtifactError::PolicyDenied.into());
        }
        for image in prepared.review_artifacts() {
            if !guard.allows_review_artifact(prepared.repository(), image.name()) {
                return Err(ArtifactError::PolicyDenied.into());
            }
            guard.scan_bytes(image.name().as_bytes())?;
            guard.scan_bytes(image.bytes())?;
            guard.validate_and_scan_image(image)?;
        }
        self.submit_verified(
            candidate,
            action,
            approved_digest,
            provider,
            prepared,
            descriptors,
        )
        .await
        .map(|(result, _)| result)
    }

    /// For the scheduler only: the same immutable prepared value was just
    /// built by the concrete image guard in blocking preflight under the
    /// current exact-Run grant. Still verify candidate, evidence and approval
    /// before interacting with the provider.
    pub(crate) async fn submit_preflighted(
        &self,
        candidate: &VerifiedCandidate,
        action: &ArtifactPullRequest,
        approved_digest: &[u8; 32],
        provider: &impl ArtifactPrProvider,
        prepared: &PreparedImplementationArtifact,
    ) -> Result<(GithubPullRequestResult, [u8; 32]), EvidenceError> {
        let descriptors = self.verify_submission(candidate, action, approved_digest, prepared)?;
        self.submit_verified(
            candidate,
            action,
            approved_digest,
            provider,
            prepared,
            descriptors,
        )
        .await
    }

    fn verify_submission(
        &self,
        candidate: &VerifiedCandidate,
        action: &ArtifactPullRequest,
        approved_digest: &[u8; 32],
        prepared: &PreparedImplementationArtifact,
    ) -> Result<Vec<Image>, EvidenceError> {
        if &action.approval_digest() != approved_digest {
            return Err(HandoffError::ApprovalMismatch.into());
        }
        if action.candidate() != &candidate.receipt {
            return Err(HandoffError::TestMismatch.into());
        }
        candidate.reverify()?;
        let staging = candidate
            .git_dir
            .ancestors()
            .nth(3)
            .ok_or(EvidenceError::Store)?;
        if self.root.starts_with(staging) || staging.starts_with(&self.root) {
            return Err(EvidenceError::Store);
        }
        let descriptors = images(prepared);
        let receipt = candidate.receipt();
        if receipt.identity.repository != prepared.repository()
            || receipt.base_sha() != prepared.base_sha()
            || match &action.test.docker_review {
                Some(binding) => {
                    // The Docker-tested batch is text-only. The independently
                    // validated attachment must match the approved test proof.
                    receipt.evidence_sha256.is_some()
                        || descriptors.len() != 1
                        || prepared.review_artifacts().first().is_none_or(|image| {
                            image.name() != crate::offline_docker::SCREENSHOT_NAME
                                || <[u8; 32]>::from(Sha256::digest(image.bytes()))
                                    != binding.screenshot_sha256
                        })
                }
                None => {
                    receipt.identity.batch_sha256 != hex(prepared.manifest_sha256())
                        || descriptors.is_empty()
                        || image_digest(&descriptors) != receipt.evidence_sha256
                }
            }
        {
            return Err(EvidenceError::Mismatch);
        }
        check_limits(&descriptors)?;
        Ok(descriptors)
    }

    async fn submit_verified(
        &self,
        candidate: &VerifiedCandidate,
        action: &ArtifactPullRequest,
        approved_digest: &[u8; 32],
        provider: &impl ArtifactPrProvider,
        prepared: &PreparedImplementationArtifact,
        descriptors: Vec<Image>,
    ) -> Result<(GithubPullRequestResult, [u8; 32]), EvidenceError> {
        check_dir(&self.root)?;
        let result = candidate
            .submit_pull_request_inner(action, approved_digest, provider)
            .await?;
        candidate.reverify()?;
        let record = Record {
            version: 1,
            action_sha256: *approved_digest,
            test: action.test.clone(),
            pr_node: action.pr_node.clone(),
            pr: ReviewPr {
                number: result.pull_request_number,
                head_sha: result.commit_sha.clone(),
            },
            images: descriptors,
        };
        let digest = self.publish(&record, prepared)?;
        Ok((result, digest))
    }

    /// Supply the server-owned action and exact PR revision being reviewed.
    /// Authorize the authenticated requester against the requested Run before
    /// probing storage; never pass a request-controlled authorization policy.
    pub fn retrieve(
        &self,
        access: &impl EvidenceAccess,
        requested_run: RunId,
        action: &ArtifactPullRequest,
        pr: &ReviewPr,
    ) -> Result<Vec<ReviewEvidence>, EvidenceError> {
        let identity = &action.candidate().identity;
        if requested_run != identity.run_id
            || !access.can_read_run(requested_run, &identity.repository)
        {
            return Err(EvidenceError::Denied);
        }
        check_dir(&self.root)?;
        let digest = action.approval_digest();
        let dir = self.slot(&digest);
        let record = read_record(&dir)?;
        if record.version != 1
            || record.action_sha256 != digest
            || record.test != action.test
            || record.pr_node != action.pr_node
            || !matches_test_evidence(&record.test, &record.images)
        {
            return Err(EvidenceError::Mismatch);
        }
        if &record.pr != pr {
            return Err(EvidenceError::NotFound);
        }
        read_images(&dir, record.images)
    }

    /// Read one image against an independently authorized, verified worker
    /// publication. The action and record digests must come from trusted DB
    /// state; the caller must first check current access and live PR revision.
    pub fn retrieve_published(
        &self,
        access: &impl EvidenceAccess,
        run: RunId,
        node: &str,
        publication: &autofactum_storage::CandidateEvidencePublication,
        name: &str,
    ) -> Result<ReviewEvidence, EvidenceError> {
        let (dir, record) = self.published_record(access, run, node, publication)?;
        let image = record
            .images
            .into_iter()
            .find(|image| image.name == name)
            .ok_or(EvidenceError::NotFound)?;
        read_images(&dir, vec![image])?
            .pop()
            .ok_or(EvidenceError::NotFound)
    }

    /// Discover only names from the same verified, authorized private receipt.
    /// Image integrity is checked separately on every download.
    pub fn list_published(
        &self,
        access: &impl EvidenceAccess,
        run: RunId,
        node: &str,
        publication: &autofactum_storage::CandidateEvidencePublication,
    ) -> Result<Vec<String>, EvidenceError> {
        let (_, record) = self.published_record(access, run, node, publication)?;
        Ok(record.images.into_iter().map(|image| image.name).collect())
    }

    fn published_record(
        &self,
        access: &impl EvidenceAccess,
        run: RunId,
        node: &str,
        publication: &autofactum_storage::CandidateEvidencePublication,
    ) -> Result<(PathBuf, Record), EvidenceError> {
        if !access.can_read_run(run, &publication.repository) {
            return Err(EvidenceError::Denied);
        }
        check_dir(&self.root)?;
        let dir = self.slot(&publication.action_sha256);
        check_dir(&dir)?;
        let bytes = read_file(&dir.join("receipt.json"), MAX_RECORD_BYTES)?;
        if Sha256::digest(&bytes)[..] != publication.record_sha256 {
            return Err(EvidenceError::Mismatch);
        }
        let record: Record = serde_json::from_slice(&bytes).map_err(|_| EvidenceError::Mismatch)?;
        let candidate = &record.test.candidate;
        if record.version != 1
            || record.action_sha256 != publication.action_sha256
            || record.pr_node != node
            || candidate.identity.run_id != run
            || candidate.identity.repository != publication.repository
            || i64::try_from(record.pr.number).ok() != Some(publication.pull_request_number)
            || record.pr.head_sha != publication.head_sha
            || !matches_test_evidence(&record.test, &record.images)
        {
            return Err(EvidenceError::Mismatch);
        }
        check_limits(&record.images)?;
        Ok((dir, record))
    }

    /// Only unpublished crash debris is eligible, after a positive operator-
    /// configured lease. Published receipts and images are never aged out here.
    pub fn reap_abandoned(&self, lease: Duration) -> Result<usize, EvidenceError> {
        if lease.is_zero() {
            return Err(EvidenceError::Store);
        }
        let _lock = self.lock()?;
        let now = SystemTime::now();
        let mut reaped = 0;
        for entry in io_result(fs::read_dir(&self.root))? {
            let entry = io_result(entry)?;
            if io_result(entry.file_type())?.is_dir()
                && entry
                    .file_name()
                    .as_encoded_bytes()
                    .starts_with(b"attempt-")
                && now
                    .duration_since(io_result(io_result(entry.metadata())?.modified())?)
                    .is_ok_and(|age| age >= lease)
            {
                io_result(fs::remove_dir_all(entry.path()))?;
                reaped += 1;
            }
        }
        sync_dir(&self.root).map_err(|_| EvidenceError::Store)?;
        Ok(reaped)
    }

    fn slot(&self, digest: &[u8; 32]) -> PathBuf {
        self.root.join(hex(digest))
    }

    fn lock(&self) -> Result<File, EvidenceError> {
        check_dir(&self.root)?;
        let file = io_result(
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(self.root.join("lock")),
        )?;
        io_result(file.lock())?;
        Ok(file)
    }

    fn publish(
        &self,
        record: &Record,
        prepared: &PreparedImplementationArtifact,
    ) -> Result<[u8; 32], EvidenceError> {
        let bytes = serde_json::to_vec(record).map_err(|_| EvidenceError::Store)?;
        if bytes.len() > MAX_RECORD_BYTES {
            return Err(EvidenceError::Store);
        }
        let _lock = self.lock()?;
        let dest = self.slot(&record.action_sha256);
        match read_record(&dest) {
            Ok(existing) if &existing == record => {
                read_images(&dest, existing.images)?;
            }
            Ok(_) => return Err(EvidenceError::Mismatch),
            Err(EvidenceError::NotFound) => {
                let draft = io_result(
                    tempfile::Builder::new()
                        .prefix("attempt-")
                        .permissions(fs::Permissions::from_mode(0o700))
                        .tempdir_in(&self.root),
                )?;
                for image in prepared.review_artifacts() {
                    let path = draft.path().join(hex(image.sha256()));
                    match fs::symlink_metadata(&path) {
                        Ok(_) => {} // equal digests within one attachment share bytes
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {
                            write_file(&path, image.bytes())?;
                        }
                        Err(_) => return Err(EvidenceError::Store),
                    }
                }
                write_file(&draft.path().join("receipt.json"), &bytes)?;
                sync_dir(draft.path()).map_err(|_| EvidenceError::Store)?;
                io_result(fs::rename(draft.path(), dest))?;
            }
            Err(error) => return Err(error),
        }
        sync_dir(&self.root).map_err(|_| EvidenceError::Store)?;
        Ok(Sha256::digest(&bytes).into())
    }
}

fn read_record(path: &Path) -> Result<Record, EvidenceError> {
    check_dir(path)?;
    let bytes = read_file(&path.join("receipt.json"), MAX_RECORD_BYTES)?;
    serde_json::from_slice(&bytes).map_err(|_| EvidenceError::Mismatch)
}

fn check_limits(images: &[Image]) -> Result<(), ArtifactError> {
    let limits = ArtifactPolicy::default();
    if images.is_empty() || images.len() > limits.max_review_artifacts {
        return Err(ArtifactError::TooManyArtifacts);
    }
    let mut total = 0;
    for image in images {
        if image.size == 0 || image.size > limits.max_binary_bytes {
            return Err(ArtifactError::SizeExceeded);
        }
        total += image.size;
        if total > limits.max_total_bytes {
            return Err(ArtifactError::SizeExceeded);
        }
        if !matches!(image.media_type.as_str(), "image/png" | "image/webp") {
            return Err(ArtifactError::BinaryRejected);
        }
    }
    Ok(())
}

fn read_images(dir: &Path, images: Vec<Image>) -> Result<Vec<ReviewEvidence>, EvidenceError> {
    check_limits(&images).map_err(|_| EvidenceError::Mismatch)?;
    images
        .into_iter()
        .map(|image| {
            let bytes = read_file(&dir.join(hex(&image.sha256)), image.size)?;
            if bytes.len() != image.size || Sha256::digest(&bytes)[..] != image.sha256 {
                return Err(EvidenceError::Mismatch);
            }
            Ok(ReviewEvidence {
                name: image.name,
                media_type: image.media_type,
                sha256: image.sha256,
                bytes,
            })
        })
        .collect()
}

fn check_dir(path: &Path) -> Result<(), EvidenceError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() && meta.permissions().mode() & 0o777 == 0o700 => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(EvidenceError::NotFound),
        _ => Err(EvidenceError::Store),
    }
}

fn read_file(path: &Path, max: usize) -> Result<Vec<u8>, EvidenceError> {
    let meta = fs::symlink_metadata(path).map_err(|_| EvidenceError::Mismatch)?;
    if !meta.is_file() || meta.permissions().mode() & 0o777 != 0o600 || meta.len() > max as u64 {
        return Err(EvidenceError::Mismatch);
    }
    let mut bytes = Vec::new();
    io_result(
        io_result(File::open(path))?
            .take(max as u64 + 1)
            .read_to_end(&mut bytes),
    )?;
    if bytes.len() > max {
        return Err(EvidenceError::Mismatch);
    }
    Ok(bytes)
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), EvidenceError> {
    let mut file = io_result(
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path),
    )?;
    io_result(file.write_all(bytes))?;
    io_result(file.sync_all())
}

fn io_result<T>(result: io::Result<T>) -> Result<T, EvidenceError> {
    result.map_err(|_| EvidenceError::Store)
}
