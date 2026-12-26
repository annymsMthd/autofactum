//! Opt-in exact-candidate test and PR handoff. No deployed provider is registered.

use super::*;
use autofactum_github_adapter::{FileChange, GithubPullRequestResult, PullRequestPlan};
use autofactum_script_runner::CandidateProfileIdentity;
mod evidence;
mod github;
pub(super) use evidence::evidence_digest;
pub use evidence::{EvidenceAccess, EvidenceError, ReviewEvidence, ReviewEvidenceStore, ReviewPr};
pub use github::GithubArtifactPrProvider;

use std::{collections::BTreeMap, os::unix::ffi::OsStrExt};

#[derive(Debug, Error, PartialEq, Eq)]
pub enum HandoffError {
    #[error(transparent)]
    Staging(#[from] StagingError),
    #[error("candidate cannot be represented by the isolated runner or PR plan")]
    UnsupportedTree,
    #[error("test execution did not succeed")]
    TestFailed,
    #[error("test checkout no longer matches the candidate")]
    CheckoutDrift,
    #[error("test receipt does not match the candidate")]
    TestMismatch,
    #[error("artifact PR plan is invalid")]
    InvalidPlan,
    #[error("approval does not match the exact artifact PR action")]
    ApprovalMismatch,
    #[error("artifact PR requires the validated review evidence handoff")]
    EvidenceRequired,
    #[error("remote base, branch or PR does not match the artifact action")]
    RemoteDrift,
    #[error("artifact PR submission is unresolved; reconcile without resubmitting")]
    Unresolved,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateTestReceipt {
    candidate: CandidateReceipt,
    test_node: String,
    runtime_sha256: [u8; 32],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    execution: Option<TestExecutionBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    docker_review: Option<DockerReviewBinding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    offline_validation: Option<OfflineValidationBinding>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DockerReviewBinding {
    receipt_sha256: [u8; 32],
    screenshot_sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OfflineValidationBinding {
    receipt_sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TestExecutionBinding {
    profile: CandidateProfileIdentity,
    command_sha256: [u8; 32],
}

impl CandidateTestReceipt {
    pub(crate) fn from_docker_review(
        candidate: CandidateReceipt,
        test_node: String,
        runtime_sha256: [u8; 32],
        receipt_sha256: [u8; 32],
        screenshot_sha256: [u8; 32],
    ) -> Self {
        Self {
            candidate,
            test_node,
            runtime_sha256,
            execution: None,
            docker_review: Some(DockerReviewBinding {
                receipt_sha256,
                screenshot_sha256,
            }),
            offline_validation: None,
        }
    }

    pub(crate) fn from_offline_validation(
        candidate: CandidateReceipt,
        test_node: String,
        runtime_sha256: [u8; 32],
        receipt_sha256: [u8; 32],
    ) -> Self {
        Self {
            candidate,
            test_node,
            runtime_sha256,
            execution: None,
            docker_review: None,
            offline_validation: Some(OfflineValidationBinding { receipt_sha256 }),
        }
    }

    pub(crate) fn bind_execution(
        &mut self,
        profile: CandidateProfileIdentity,
        command_sha256: [u8; 32],
    ) {
        self.execution = Some(TestExecutionBinding {
            profile,
            command_sha256,
        });
    }

    pub(crate) fn matches_test(
        &self,
        candidate: &CandidateReceipt,
        node: &str,
        profile: &CandidateProfileIdentity,
        command_sha256: &[u8; 32],
        runtime_sha256: &[u8; 32],
    ) -> bool {
        self.docker_review.is_none()
            && self.offline_validation.is_none()
            && &self.candidate == candidate
            && self.test_node == node
            && &self.runtime_sha256 == runtime_sha256
            && self.execution.as_ref().is_some_and(|binding| {
                &binding.profile == profile && &binding.command_sha256 == command_sha256
            })
    }

    pub(crate) fn runtime_sha256(&self) -> &[u8; 32] {
        &self.runtime_sha256
    }
}

#[derive(Debug, Serialize)]
pub struct ArtifactPullRequest {
    test: CandidateTestReceipt,
    pr_node: String,
    plan: PullRequestPlan,
    modes: BTreeMap<String, String>,
}

impl ArtifactPullRequest {
    pub fn plan(&self) -> &PullRequestPlan {
        &self.plan
    }

    pub fn candidate(&self) -> &CandidateReceipt {
        &self.test.candidate
    }

    pub(crate) fn runtime_sha256(&self) -> &[u8; 32] {
        self.test.runtime_sha256()
    }

    pub(crate) fn matches_test_receipt(&self, test: &CandidateTestReceipt) -> bool {
        &self.test == test
    }

    pub(crate) fn matches_docker_proof(&self, receipt: &[u8; 32], screenshot: &[u8; 32]) -> bool {
        self.test.docker_review.as_ref().is_some_and(|binding| {
            &binding.receipt_sha256 == receipt && &binding.screenshot_sha256 == screenshot
        })
    }

    pub fn modes(&self) -> &BTreeMap<String, String> {
        &self.modes
    }

    pub fn approval_digest(&self) -> [u8; 32] {
        let mut digest = Sha256::new();
        digest.update(b"autofactum:artifact-pr:v1\0");
        digest.update(serde_json::to_vec(self).expect("artifact PR is serializable"));
        digest.finalize().into()
    }
}

pub fn artifact_pr_head_branch(run: RunId, node: &str) -> String {
    let run = run.into_uuid().simple();
    let node_hash = hex(&Sha256::digest(node.as_bytes()));
    format!("autofactum/artifact-{run}-{node_hash}")
}

pub struct ArtifactPrMetadata<'a> {
    pub node_id: &'a str,
    pub base_branch: &'a str,
    pub title: &'a str,
    pub commit_message: &'a str,
    pub body: &'a str,
}

impl VerifiedCandidate {
    // Compare the durable receipt as well as checking object integrity and refs.
    fn reverify(&self) -> Result<(), HandoffError> {
        let invalid = |_| StagingError::InvalidCandidate;
        let path = self.git_dir.with_file_name("receipt.json");
        let bytes = fs::read(path).map_err(invalid)?;
        if serde_json::from_slice::<CandidateReceipt>(&bytes)
            .ok()
            .as_ref()
            != Some(&self.receipt)
        {
            return Err(StagingError::InvalidCandidate.into());
        }
        verify_objects(&self.git_dir, &self.receipt).map_err(|_| StagingError::InvalidCandidate)?;
        Ok(())
    }

    /// The trusted runner must enforce isolation (no access to the store or
    /// credentials), wait for its descendants to stop and attest successful
    /// execution. Put generated outputs outside the source snapshot.
    pub fn test_in(
        &self,
        scratch_root: &Path,
        test_node: &str,
        run_isolated: impl FnOnce(&Path) -> Result<[u8; 32], HandoffError>,
    ) -> Result<CandidateTestReceipt, HandoffError> {
        self.test_snapshot(scratch_root, test_node, None, |path, _| run_isolated(path))
    }

    pub(crate) fn test_snapshot(
        &self,
        scratch_root: &Path,
        test_node: &str,
        limits: Option<(usize, usize)>,
        run_isolated: impl FnOnce(&Path, Vec<(String, bool)>) -> Result<[u8; 32], HandoffError>,
    ) -> Result<CandidateTestReceipt, HandoffError> {
        self.reverify()?;
        let scratch_root = store(scratch_root.canonicalize())?;
        let staging_root = self.git_dir.ancestors().nth(3).ok_or(StagingError::Store)?;
        if scratch_root.starts_with(staging_root) {
            return Err(StagingError::Store.into());
        }
        let checkout = store(tempfile::tempdir_in(scratch_root))?;
        let mut cmd = repo(&self.git_dir);
        cmd.args(["ls-tree", "-rzl", "--full-tree", self.receipt.tree_sha()]);
        let mut snapshot = BTreeMap::new();
        let mut manifest = Vec::new();
        let mut total_bytes = 0usize;
        for row in run(cmd, None)?
            .split(|byte| *byte == 0)
            .filter(|row| !row.is_empty())
        {
            let tab = row
                .iter()
                .position(|byte| *byte == b'\t')
                .ok_or(HandoffError::UnsupportedTree)?;
            let header =
                std::str::from_utf8(&row[..tab]).map_err(|_| HandoffError::UnsupportedTree)?;
            let path = Path::new(OsStr::from_bytes(&row[tab + 1..]));
            let mode = if header.starts_with("100644 blob ") {
                0o644
            } else if header.starts_with("100755 blob ") {
                0o755
            } else {
                return Err(HandoffError::UnsupportedTree);
            };
            if path
                .as_os_str()
                .as_bytes()
                .split(|b| *b == b'/')
                .any(|p| matches!(p, b"" | b"." | b"..") || p.eq_ignore_ascii_case(b".git"))
            {
                return Err(HandoffError::UnsupportedTree);
            }
            let mut fields = header.split_ascii_whitespace();
            let object = fields.nth(2).ok_or(HandoffError::UnsupportedTree)?;
            if let Some((max_files, max_bytes)) = limits {
                let size = fields
                    .next()
                    .and_then(|s| s.parse::<usize>().ok())
                    .ok_or(HandoffError::UnsupportedTree)?;
                total_bytes = total_bytes
                    .checked_add(size)
                    .filter(|total| *total <= max_bytes)
                    .ok_or(HandoffError::UnsupportedTree)?;
                if manifest.len() >= max_files {
                    return Err(HandoffError::UnsupportedTree);
                }
                let name = path.to_str().ok_or(HandoffError::UnsupportedTree)?;
                manifest.push((name.to_owned(), mode == 0o755));
            }
            let bytes = blob(&self.git_dir, object)?;
            let target = checkout.path().join(path);
            store(fs::create_dir_all(
                target.parent().ok_or(StagingError::Store)?,
            ))?;
            let mut file = store(
                OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&target),
            )?;
            store(file.write_all(&bytes))?;
            store(file.set_permissions(fs::Permissions::from_mode(mode)))?;
            snapshot.insert(
                path.to_owned(),
                (mode, <[u8; 32]>::from(Sha256::digest(&bytes))),
            );
        }

        let runtime_sha256 = run_isolated(checkout.path(), manifest)?;
        if verify_checkout(checkout.path(), &snapshot).ok() != Some(snapshot.len()) {
            return Err(HandoffError::CheckoutDrift);
        }
        self.reverify()?;
        Ok(CandidateTestReceipt {
            candidate: self.receipt.clone(),
            test_node: test_node.into(),
            runtime_sha256,
            execution: None,
            docker_review: None,
            offline_validation: None,
        })
    }

    /// Produces full text changes from verified Git blobs. Modes accompany the
    /// adapter's text plan so executable replacements cannot silently become 0644.
    pub fn plan_pull_request(
        &self,
        test: &CandidateTestReceipt,
        metadata: ArtifactPrMetadata<'_>,
    ) -> Result<ArtifactPullRequest, HandoffError> {
        if test.candidate != self.receipt {
            return Err(HandoffError::TestMismatch);
        }
        self.reverify()?;
        let mut cmd = repo(&self.git_dir);
        cmd.args([
            "diff-tree",
            "-r",
            "--no-commit-id",
            "--no-renames",
            "--name-only",
            "-z",
            self.receipt.base_sha(),
            self.receipt.tree_sha(),
        ]);
        let mut files = Vec::new();
        let mut modes = BTreeMap::new();
        for path in run(cmd, None)?
            .split(|byte| *byte == 0)
            .filter(|path| !path.is_empty())
        {
            let path = std::str::from_utf8(path).map_err(|_| HandoffError::UnsupportedTree)?;
            let (mode, object) = tree_entry(&self.git_dir, self.receipt.tree_sha(), path)?
                .ok_or(HandoffError::UnsupportedTree)?;
            let content = String::from_utf8(blob(&self.git_dir, &object)?)
                .map_err(|_| HandoffError::UnsupportedTree)?;
            files.push(FileChange {
                path: path.into(),
                content,
            });
            modes.insert(path.into(), mode.into());
        }
        let plan = PullRequestPlan {
            repository: self.receipt.identity.repository.clone(),
            base_branch: metadata.base_branch.into(),
            head_branch: artifact_pr_head_branch(self.receipt.identity.run_id, metadata.node_id),
            commit_message: metadata.commit_message.into(),
            title: metadata.title.into(),
            body: metadata.body.into(),
            files,
        }
        .normalized()
        .map_err(|_| HandoffError::InvalidPlan)?;
        Ok(ArtifactPullRequest {
            test: test.clone(),
            pr_node: metadata.node_id.into(),
            plan,
            modes,
        })
    }
}

fn blob(git: &Path, object: &str) -> Result<Vec<u8>, StagingError> {
    let mut cmd = repo(git);
    cmd.args(["cat-file", "blob", object]);
    run(cmd, None)
}

fn verify_checkout(
    root: &Path,
    snapshot: &BTreeMap<PathBuf, (u32, [u8; 32])>,
) -> Result<usize, HandoffError> {
    fn visit(
        root: &Path,
        dir: &Path,
        snapshot: &BTreeMap<PathBuf, (u32, [u8; 32])>,
    ) -> Result<usize, HandoffError> {
        if !store(fs::symlink_metadata(dir))?.is_dir() {
            return Err(HandoffError::CheckoutDrift);
        }
        let mut files = 0;
        for entry in store(fs::read_dir(dir))? {
            let entry = store(entry)?;
            let path = entry.path();
            let meta = store(fs::symlink_metadata(&path))?;
            let relative = path
                .strip_prefix(root)
                .map_err(|_| HandoffError::CheckoutDrift)?;
            if meta.is_dir()
                && snapshot
                    .range(relative.to_owned()..)
                    .next()
                    .is_some_and(|(candidate, _)| candidate.starts_with(relative))
            {
                files += visit(root, &path, snapshot)?;
            } else if meta.is_file()
                && snapshot.get(relative).is_some_and(|&(mode, digest)| {
                    meta.permissions().mode() & 0o7777 == mode
                        && fs::read(&path).is_ok_and(|bytes| Sha256::digest(bytes)[..] == digest)
                })
            {
                files += 1;
            } else {
                return Err(HandoffError::CheckoutDrift);
            }
        }
        Ok(files)
    }
    visit(root, root, snapshot)
}

/// Trusted adapter observations must come from the target repository: inspect
/// the branch commit and PRs in all states, not just a first open match.
/// Return Conflict for partial, ambiguous or foreign state.
pub enum ArtifactPrObservation {
    Absent {
        base_sha: String,
    },
    Conflict,
    Present {
        branch_head: String,
        parent_sha: String,
        tree_sha: String,
        action_digest: [u8; 32],
        base_branch: String,
        result: Box<GithubPullRequestResult>,
    },
}

#[allow(async_fn_in_trait)]
pub trait ArtifactPrProvider {
    /// Read-only; failure must not be reported as absence.
    async fn observe(
        &self,
        action: &ArtifactPullRequest,
    ) -> Result<ArtifactPrObservation, HandoffError>;

    /// One attempt only, with no retries on uncertain responses. The adapter
    /// must reject base/branch drift before writing, use the pinned parent,
    /// verify the resulting tree before publishing the branch, never force
    /// update, and put the artifact action digest in the commit lineage.
    async fn submit_once(&self, action: &ArtifactPullRequest) -> Result<(), HandoffError>;
}

impl VerifiedCandidate {
    /// approved_digest must come from the trusted approval gate, never from
    /// model output or the executor recomputing its own authorization.
    pub async fn submit_pull_request(
        &self,
        action: &ArtifactPullRequest,
        approved_digest: &[u8; 32],
        provider: &impl ArtifactPrProvider,
    ) -> Result<GithubPullRequestResult, HandoffError> {
        if action.candidate().evidence_sha256.is_some() || action.test.docker_review.is_some() {
            return Err(HandoffError::EvidenceRequired);
        }
        self.submit_pull_request_inner(action, approved_digest, provider)
            .await
    }

    async fn submit_pull_request_inner(
        &self,
        action: &ArtifactPullRequest,
        approved_digest: &[u8; 32],
        provider: &impl ArtifactPrProvider,
    ) -> Result<GithubPullRequestResult, HandoffError> {
        let digest = action.approval_digest();
        if &digest != approved_digest {
            return Err(HandoffError::ApprovalMismatch);
        }
        if action.test.candidate != self.receipt {
            return Err(HandoffError::TestMismatch);
        }
        self.reverify()?;
        // One durable intent across all candidates for this Run/PR node.
        let root = self.git_dir.ancestors().nth(3).ok_or(StagingError::Store)?;
        let journal = root.join("pr-intents");
        private_dir(&journal)?;
        sync_dir(root)?;
        let operation = journal.join(&action.plan.head_branch["autofactum/".len()..]);
        private_dir(&operation)?;
        sync_dir(&journal)?;
        let lock = store(
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(operation.join("lock")),
        )?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(StagingError::Busy.into()),
            Err(TryLockError::Error(_)) => return Err(StagingError::Store.into()),
        }
        let intent = operation.join("intent");
        match fs::read(&intent) {
            Ok(recorded) if recorded == digest => {
                return reconcile(action, digest, provider.observe(action).await?);
            }
            Ok(_) => return Err(HandoffError::Unresolved),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(StagingError::Store.into()),
        }
        match provider.observe(action).await? {
            ArtifactPrObservation::Absent { base_sha } if base_sha == self.receipt.base_sha() => {}
            _ => return Err(HandoffError::RemoteDrift),
        }
        self.reverify()?;
        let mut file = store(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(intent),
        )?;
        store(file.write_all(&digest))?;
        store(file.sync_all())?;
        sync_dir(&operation)?;
        // No automatic resend even if readback later finds nothing; absence
        // cannot prove the first request never reached the provider.
        provider
            .submit_once(action)
            .await
            .map_err(|_| HandoffError::Unresolved)?;
        reconcile(action, digest, provider.observe(action).await?)
    }
}

fn reconcile(
    action: &ArtifactPullRequest,
    digest: [u8; 32],
    observation: ArtifactPrObservation,
) -> Result<GithubPullRequestResult, HandoffError> {
    match observation {
        ArtifactPrObservation::Present {
            branch_head,
            parent_sha,
            tree_sha,
            action_digest,
            base_branch,
            result,
        } if branch_head == result.commit_sha
            && parse_oid(branch_head.as_bytes().to_vec()).is_ok()
            && parent_sha == action.candidate().base_sha()
            && tree_sha == action.candidate().tree_sha()
            && action_digest == digest
            && base_branch == action.plan.base_branch
            && result.branch == action.plan.head_branch
            && result.repository == action.plan.repository
            && result.pull_request_number > 0
            && !result.pull_request_url.is_empty() =>
        {
            Ok(*result)
        }
        ArtifactPrObservation::Absent { .. } => Err(HandoffError::Unresolved),
        _ => Err(HandoffError::RemoteDrift),
    }
}
