//! Local-only staging for prepared implementation artifacts. Not a workflow executor.
use std::{
    ffi::{OsStr, OsString},
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use autofactum_domain::RunId;
use autofactum_workflow_schema::PreparedImplementationArtifact;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

mod handoff;
pub use handoff::*;

const BASE: &str = "refs/autofactum/base";
const CANDIDATE: &str = "refs/autofactum/candidate";

#[derive(Debug, Error, PartialEq, Eq)]
pub enum StagingError {
    #[error("artifact staging store is unavailable")]
    Store,
    #[error("artifact staging is already in progress")]
    Busy,
    #[error("artifact source does not match the inspected repository")]
    RepositoryMismatch,
    #[error("artifact source does not match the inspected base")]
    BaseMismatch,
    #[error("artifact target does not match the inspected file or path")]
    TargetMismatch,
    #[error("artifact Git operation failed")]
    Git,
    #[error("published artifact candidate failed verification")]
    InvalidCandidate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    run_id: RunId,
    node_id: String,
    repository: String,
    base_sha: String,
    batch_sha256: String,
}

/// Lineage and object identity only; no change payloads or checkout paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateReceipt {
    version: u32,
    identity: Identity,
    tree_sha: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    evidence_sha256: Option<[u8; 32]>,
}

impl CandidateReceipt {
    pub(crate) fn matches_run(
        &self,
        run: RunId,
        repository: &str,
        dependencies: &[String],
    ) -> bool {
        self.identity.run_id == run
            && self.identity.repository == repository
            && dependencies.contains(&self.identity.node_id)
    }

    pub fn base_sha(&self) -> &str {
        &self.identity.base_sha
    }

    pub fn tree_sha(&self) -> &str {
        &self.tree_sha
    }
}

#[derive(Debug, Clone)]
pub struct VerifiedCandidate {
    receipt: CandidateReceipt,
    git_dir: PathBuf,
}

impl VerifiedCandidate {
    pub fn receipt(&self) -> &CandidateReceipt {
        &self.receipt
    }

    /// Pin the published receipt bytes for the trusted operator preflight.
    /// A digest must be obtained from this verified handle, not from intake
    /// or by hashing an unverified receipt in the staging directory.
    pub fn docker_preflight_receipt_sha256(&self) -> Result<String, StagingError> {
        Ok(hex(&Sha256::digest(encode(&self.receipt)?)))
    }

    pub(crate) fn verify_offline_receipt(&self) -> Result<(), StagingError> {
        verify_objects(&self.git_dir, &self.receipt)?;
        let receipt_path = self
            .git_dir
            .parent()
            .ok_or(StagingError::InvalidCandidate)?
            .join("receipt.json");
        let metadata =
            fs::symlink_metadata(&receipt_path).map_err(|_| StagingError::InvalidCandidate)?;
        let expected = encode(&self.receipt)?;
        if !metadata.is_file()
            || metadata.len() != expected.len() as u64
            || fs::read(receipt_path).map_err(|_| StagingError::InvalidCandidate)? != expected
        {
            return Err(StagingError::InvalidCandidate);
        }
        Ok(())
    }

    /// Compute (without writing) the commit both mixed validators must test.
    /// The publication tree is unchanged; the message binds the attempt.
    pub(crate) fn offline_mixed_commit(
        &self,
        grant_id: uuid::Uuid,
        receipt_sha256: &str,
    ) -> Result<String, StagingError> {
        self.verify_offline_receipt()?;
        let body = format!(
            "tree {}\nparent {}\n\
             author Candidate <candidate@invalid> 946684800 +0000\n\
             committer Candidate <candidate@invalid> 946684800 +0000\n\n\
             Exact staged candidate {grant_id} {receipt_sha256}\n",
            self.receipt.tree_sha(),
            self.receipt.base_sha(),
        );
        let mut cmd = repo(&self.git_dir);
        cmd.args(["hash-object", "-t", "commit", "--stdin"]);
        parse_oid(run(cmd, Some(body.as_bytes()))?)
    }

    pub(crate) fn offline_frontend_tree(&self) -> Result<String, StagingError> {
        self.verify_offline_receipt()?;
        oid(
            &self.git_dir,
            &format!("{}:frontend", self.receipt.tree_sha),
        )
    }

    pub(crate) fn review_diff(&self) -> Result<String, StagingError> {
        verify_objects(&self.git_dir, &self.receipt)?;
        let mut cmd = repo(&self.git_dir);
        cmd.args([
            "diff-tree",
            "-r",
            "-p",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--full-index",
            "--binary",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            self.receipt.base_sha(),
            self.receipt.tree_sha(),
            "--",
        ]);
        const MAX_DIFF: u64 = 32 * 1024 * 1024;
        use std::io::Read as _;
        let mut child = cmd
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|_| StagingError::Git)?;
        let mut bytes = Vec::new();
        let read = child
            .stdout
            .take()
            .expect("piped Git stdout")
            .take(MAX_DIFF + 1)
            .read_to_end(&mut bytes);
        if read.is_err() || bytes.len() as u64 > MAX_DIFF {
            let _ = child.kill();
        }
        if !child.wait().map_err(|_| StagingError::Git)?.success()
            || read.is_err()
            || bytes.is_empty()
            || bytes.len() as u64 > MAX_DIFF
        {
            return Err(StagingError::InvalidCandidate);
        }
        String::from_utf8(bytes).map_err(|_| StagingError::InvalidCandidate)
    }

    /// Read-only object source. Never give a test process write access to this
    /// directory; use a separate checkout and verify the tree again at handoff.
    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }
}

/// The caller binds the local repository to server-owned inspection identity.
/// This is a trusted local path, never a model-supplied path or Git URL.
pub struct TrustedArtifactSource<'a> {
    pub repository: &'a str,
    pub local_repository: &'a Path,
}

/// Requires a pre-created, private worker directory on a persistent local
/// filesystem supporting advisory locks, atomic rename, and directory fsync.
pub struct ArtifactStagingStore {
    root: PathBuf,
}

impl ArtifactStagingStore {
    pub fn open(root: &Path) -> Result<Self, StagingError> {
        let metadata = store(fs::symlink_metadata(root))?;
        if !metadata.is_dir() || metadata.permissions().mode() & 0o077 != 0 {
            return Err(StagingError::Store);
        }
        Ok(Self {
            root: store(root.canonicalize())?,
        })
    }

    pub(crate) fn retrieve(
        &self,
        run_id: RunId,
        node_id: &str,
        prepared: &PreparedImplementationArtifact,
    ) -> Result<VerifiedCandidate, StagingError> {
        let (identity, slot) = self.slot(run_id, node_id, prepared)?;
        verify_published(&slot.join("published"), &identity, prepared)
            .map_err(|_| StagingError::InvalidCandidate)
    }

    fn slot(
        &self,
        run_id: RunId,
        node_id: &str,
        prepared: &PreparedImplementationArtifact,
    ) -> Result<(Identity, PathBuf), StagingError> {
        let identity = Identity {
            run_id,
            node_id: node_id.into(),
            repository: prepared.repository().into(),
            base_sha: prepared.base_sha().into(),
            batch_sha256: hex(prepared.manifest_sha256()),
        };
        let key = hex(&Sha256::digest(encode(&identity)?));
        Ok((identity, self.root.join(key)))
    }

    pub fn stage(
        &self,
        run_id: RunId,
        node_id: &str,
        source: &TrustedArtifactSource<'_>,
        prepared: &PreparedImplementationArtifact,
    ) -> Result<VerifiedCandidate, StagingError> {
        self.stage_inner(run_id, node_id, source, prepared, || {})
    }

    fn stage_inner(
        &self,
        run_id: RunId,
        node_id: &str,
        source: &TrustedArtifactSource<'_>,
        prepared: &PreparedImplementationArtifact,
        after_first_write: impl FnOnce(),
    ) -> Result<VerifiedCandidate, StagingError> {
        if source.repository != prepared.repository() {
            return Err(StagingError::RepositoryMismatch);
        }
        let (identity, slot) = self.slot(run_id, node_id, prepared)?;
        private_dir(&slot)?;
        sync_dir(&self.root)?;
        let lock = store(
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .open(slot.join("lock")),
        )?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(StagingError::Busy),
            Err(TryLockError::Error(_)) => return Err(StagingError::Store),
        }

        // The lock is kept for the lifetime of this call and its inode is never
        // removed. A dead worker releases it; a live attempt is not scavenged.
        let published = slot.join("published");
        for entry in store(fs::read_dir(&slot))? {
            let entry = store(entry)?;
            if entry
                .file_name()
                .as_encoded_bytes()
                .starts_with(b"attempt-")
            {
                store(fs::remove_dir_all(entry.path()))?;
            }
        }

        let candidate = match fs::symlink_metadata(&published) {
            Ok(_) => verify_published(&published, &identity, prepared)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // A Git subprocess orphaned by a worker crash cannot write into
                // the next attempt, even if it still holds the old path open.
                let attempt = slot.join(format!("attempt-{}", uuid::Uuid::now_v7()));
                let result = build(&attempt, &identity, source, prepared, after_first_write);
                if result.is_err() {
                    // If cleanup itself is interrupted, the next attempt reaps it.
                    let _ = fs::remove_dir_all(&attempt);
                }
                let receipt = result?;
                let staged = attempt.join("result");
                store(fs::rename(staged, &published))?;
                store(fs::remove_dir_all(&attempt))?;
                VerifiedCandidate {
                    receipt,
                    git_dir: published.join("git"),
                }
            }
            Err(_) => return Err(StagingError::Store),
        };
        // Also sync on reuse: the preceding process may have stopped right
        // after rename but before syncing the containing directory.
        sync_dir(&slot)?;
        Ok(candidate)
    }
}

fn build(
    attempt: &Path,
    identity: &Identity,
    source: &TrustedArtifactSource<'_>,
    prepared: &PreparedImplementationArtifact,
    after_first_write: impl FnOnce(),
) -> Result<CandidateReceipt, StagingError> {
    let source = store(source.local_repository.canonicalize())?;
    check_source(&source, &identity.base_sha)?;
    let result = attempt.join("result");
    let git = result.join("git");
    let checkout = attempt.join("checkout");
    store(
        DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&result),
    )?;
    private_dir(&checkout)?;
    let mut cmd = git_command();
    cmd.args(["init", "--bare", "--object-format=sha1", "--template="])
        .arg(&git);
    run(cmd, None)?;
    let mut cmd = repo(&git);
    cmd.args([
        "fetch",
        "--no-tags",
        "--no-write-fetch-head",
        "--no-recurse-submodules",
        "--",
    ])
    .arg(&source)
    .arg(format!("{}:{BASE}", identity.base_sha));
    run(cmd, None)?;
    if oid(&git, &format!("{BASE}^{{commit}}"))? != identity.base_sha {
        return Err(StagingError::BaseMismatch);
    }

    let mut cmd = worktree(&git, &checkout);
    cmd.args(["read-tree", BASE]);
    run(cmd, None)?;
    let mut cmd = worktree(&git, &checkout);
    cmd.args(["checkout-index", "--all"]);
    run(cmd, None)?;

    // Check all targets before applying any file. Inspect both the Git mode
    // and the checkout; a submodule or a symlink is never a writable parent.
    let mut targets = Vec::new();
    for (path, content) in prepared.changed_files() {
        let original = prepared.original_digests()[path];
        for (end, _) in path.match_indices('/') {
            if let Some(header) = tree_header(&git, BASE, &path[..end])?
                && !header.starts_with("040000 tree ")
            {
                return Err(StagingError::TargetMismatch);
            }
        }
        let entry = tree_entry(&git, BASE, path)?;
        let target = safe_target(&checkout, path, original.is_some())?;
        let mode = match (original, entry) {
            (None, None) => "100644",
            (Some(expected), Some((mode, object))) => {
                let mut cmd = repo(&git);
                cmd.args(["cat-file", "blob", &object]);
                if Sha256::digest(run(cmd, None)?)[..] != expected
                    || Sha256::digest(store(fs::read(&target))?)[..] != expected
                {
                    return Err(StagingError::TargetMismatch);
                }
                mode
            }
            _ => return Err(StagingError::TargetMismatch),
        };
        targets.push((path, content, target, mode, original.is_some()));
    }
    check_source(&source, &identity.base_sha)?;

    let mut after_first_write = Some(after_first_write);
    for (path, content, target, mode, existed) in targets {
        store(fs::create_dir_all(
            target.parent().ok_or(StagingError::Store)?,
        ))?;
        let mut options = OpenOptions::new();
        options.write(true);
        if existed {
            options.truncate(true);
        } else {
            options.create_new(true);
        }
        store(store(options.open(&target))?.write_all(content.as_bytes()))?;
        if let Some(inject) = after_first_write.take() {
            inject();
        }
        let written = store(fs::read(target))?;
        if written != content.as_bytes() {
            return Err(StagingError::TargetMismatch);
        }
        let mut cmd = repo(&git);
        cmd.args(["hash-object", "-w", "--stdin"]);
        let object = parse_oid(run(cmd, Some(&written))?)?;
        let mut cmd = repo(&git);
        cmd.args(["update-index", "-z", "--index-info"]);
        let update = format!("{mode} {object}\t{path}\0");
        run(cmd, Some(update.as_bytes()))?;
    }
    let mut cmd = repo(&git);
    cmd.arg("write-tree");
    let tree_sha = parse_oid(run(cmd, None)?)?;
    let mut cmd = repo(&git);
    cmd.args(["update-ref", CANDIDATE, &tree_sha]);
    run(cmd, None)?;
    store(fs::remove_file(git.join("index")))?;
    let receipt = CandidateReceipt {
        version: 1,
        identity: identity.clone(),
        tree_sha,
        evidence_sha256: evidence_digest(prepared),
    };
    verify_tree(&git, &receipt, prepared)?;
    store(fs::write(result.join("receipt.json"), encode(&receipt)?))?;
    sync_tree(&result)?;
    sync_dir(attempt)?;
    Ok(receipt)
}

fn verify_published(
    published: &Path,
    identity: &Identity,
    prepared: &PreparedImplementationArtifact,
) -> Result<VerifiedCandidate, StagingError> {
    let invalid = |_| StagingError::InvalidCandidate;
    let bytes = fs::read(published.join("receipt.json")).map_err(invalid)?;
    let receipt: CandidateReceipt =
        serde_json::from_slice(&bytes).map_err(|_| StagingError::InvalidCandidate)?;
    if receipt.version != 1
        || &receipt.identity != identity
        || receipt.evidence_sha256 != evidence_digest(prepared)
    {
        return Err(StagingError::InvalidCandidate);
    }
    let git_dir = published.join("git");
    verify_tree(&git_dir, &receipt, prepared).map_err(|_| StagingError::InvalidCandidate)?;
    Ok(VerifiedCandidate { receipt, git_dir })
}

fn verify_tree(
    git: &Path,
    receipt: &CandidateReceipt,
    prepared: &PreparedImplementationArtifact,
) -> Result<(), StagingError> {
    verify_objects(git, receipt)?;
    let mut cmd = repo(git);
    cmd.args([
        "diff-tree",
        "-r",
        "--no-commit-id",
        "--no-renames",
        "--name-only",
        "-z",
        BASE,
        CANDIDATE,
    ]);
    let paths = run(cmd, None)?;
    for path in paths
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
    {
        if !std::str::from_utf8(path).is_ok_and(|path| prepared.changed_files().contains_key(path))
        {
            return Err(StagingError::InvalidCandidate);
        }
    }
    for (path, content) in prepared.changed_files() {
        let expected_mode = tree_entry(git, BASE, path)?.map_or("100644", |entry| entry.0);
        let Some((mode, object)) = tree_entry(git, CANDIDATE, path)? else {
            return Err(StagingError::InvalidCandidate);
        };
        let mut cmd = repo(git);
        cmd.args(["cat-file", "blob", &object]);
        if mode != expected_mode || run(cmd, None)? != content.as_bytes() {
            return Err(StagingError::InvalidCandidate);
        }
    }
    Ok(())
}

fn verify_objects(git: &Path, receipt: &CandidateReceipt) -> Result<(), StagingError> {
    if oid(git, &format!("{BASE}^{{commit}}"))? != receipt.identity.base_sha
        || oid(git, &format!("{CANDIDATE}^{{tree}}"))? != receipt.tree_sha
        || oid(git, CANDIDATE)? != receipt.tree_sha
    {
        return Err(StagingError::InvalidCandidate);
    }
    let mut cmd = repo(git);
    cmd.args(["fsck", "--full", "--no-reflogs", "--no-dangling"]);
    run(cmd, None)?;
    Ok(())
}

fn tree_entry(
    git: &Path,
    tree: &str,
    path: &str,
) -> Result<Option<(&'static str, String)>, StagingError> {
    let Some(header) = tree_header(git, tree, path)? else {
        return Ok(None);
    };
    let (mode, object) = if let Some(oid) = header.strip_prefix("100644 blob ") {
        ("100644", oid)
    } else if let Some(oid) = header.strip_prefix("100755 blob ") {
        ("100755", oid)
    } else {
        return Err(StagingError::TargetMismatch);
    };
    Ok(Some((mode, parse_oid(object.as_bytes().to_vec())?)))
}

fn tree_header(git: &Path, tree: &str, path: &str) -> Result<Option<String>, StagingError> {
    read_tree_header(repo(git), tree, path)
}

fn read_tree_header(
    mut cmd: Command,
    tree: &str,
    path: &str,
) -> Result<Option<String>, StagingError> {
    cmd.args(["ls-tree", "-z", "--full-tree", tree, "--", path]);
    let output = run(cmd, None)?;
    if output.is_empty() {
        return Ok(None);
    }
    let row = std::str::from_utf8(&output).map_err(|_| StagingError::TargetMismatch)?;
    let (header, name) = row.split_once('\t').ok_or(StagingError::TargetMismatch)?;
    if name.strip_suffix('\0') != Some(path) {
        return Err(StagingError::TargetMismatch);
    }
    Ok(Some(header.to_owned()))
}

fn safe_target(root: &Path, path: &str, expected_file: bool) -> Result<PathBuf, StagingError> {
    let mut target = root.to_path_buf();
    let mut components = path.split('/').peekable();
    while let Some(part) = components.next() {
        target.push(part);
        let last = components.peek().is_none();
        match fs::symlink_metadata(&target) {
            Ok(meta) if !last && meta.is_dir() => {}
            Ok(meta) if last && expected_file && meta.is_file() => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound && !expected_file => {}
            _ => return Err(StagingError::TargetMismatch),
        }
    }
    Ok(target)
}

fn git_command() -> Command {
    let mut cmd = Command::new("git");
    cmd.env_clear()
        .env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| OsString::from("/usr/bin:/bin")),
        )
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_LITERAL_PATHSPECS", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(["-c", "core.hooksPath=/dev/null", "-c", "gc.auto=0"]);
    cmd
}

fn repo(git: &Path) -> Command {
    let mut cmd = git_command();
    cmd.arg(path_arg("--git-dir=", git));
    cmd
}

fn worktree(git: &Path, checkout: &Path) -> Command {
    let mut cmd = repo(git);
    cmd.args(["-c", "core.bare=false"])
        .arg(path_arg("--work-tree=", checkout))
        .current_dir(checkout);
    cmd
}

fn path_arg(prefix: &str, path: &Path) -> OsString {
    let mut arg = OsString::from(prefix);
    arg.push(path.as_os_str());
    arg
}

pub(crate) fn check_source(source: &Path, expected: &str) -> Result<(), StagingError> {
    let mut cmd = git_command();
    cmd.args([OsStr::new("-C"), source.as_os_str()]).args([
        "rev-parse",
        "--verify",
        "HEAD^{commit}",
    ]);
    if parse_oid(run(cmd, None)?)? != expected {
        return Err(StagingError::BaseMismatch);
    }
    Ok(())
}

pub(crate) fn require_source_targets_absent(
    source: &Path,
    base: &str,
    paths: &[String],
) -> Result<(), StagingError> {
    for path in paths {
        let mut cmd = git_command();
        cmd.arg("-C").arg(source);
        // A non-recursive exact-path lookup reports trees as well as leaf entries.
        if read_tree_header(cmd, base, path)?.is_some() {
            return Err(StagingError::TargetMismatch);
        }
    }
    Ok(())
}

pub(crate) fn inspect_source(
    source: &Path,
    base: &str,
) -> Result<
    std::collections::BTreeMap<String, autofactum_workflow_schema::InspectedEntry>,
    StagingError,
> {
    use autofactum_script_runner::{MAX_SOURCE_BYTES, MAX_SOURCE_FILES};
    use autofactum_workflow_schema::InspectedEntry;
    check_source(source, base)?;
    let source_cmd = || {
        let mut cmd = git_command();
        cmd.arg("-C").arg(source);
        cmd
    };
    let mut cmd = source_cmd();
    cmd.args(["ls-tree", "-rzl", "--full-tree", base]);
    let mut entries = std::collections::BTreeMap::new();
    let mut bytes = 0usize;
    for row in run(cmd, None)?
        .split(|byte| *byte == 0)
        .filter(|row| !row.is_empty())
    {
        let row = std::str::from_utf8(row).map_err(|_| StagingError::TargetMismatch)?;
        let (header, path) = row.split_once('\t').ok_or(StagingError::Git)?;
        let mut fields = header.split_ascii_whitespace();
        let mode = fields.next().ok_or(StagingError::Git)?;
        let kind = fields.next().ok_or(StagingError::Git)?;
        let object = fields.next().ok_or(StagingError::Git)?;
        let size = fields.next().ok_or(StagingError::Git)?;
        if entries.len() >= MAX_SOURCE_FILES {
            return Err(StagingError::TargetMismatch);
        }
        let entry = if matches!(mode, "100644" | "100755") && kind == "blob" {
            let size = size.parse::<usize>().map_err(|_| StagingError::Git)?;
            bytes = bytes
                .checked_add(size)
                .filter(|size| *size <= MAX_SOURCE_BYTES)
                .ok_or(StagingError::TargetMismatch)?;
            let mut cmd = source_cmd();
            cmd.args(["cat-file", "blob", object]);
            let content = run(cmd, None)?;
            if content.len() != size {
                return Err(StagingError::Git);
            }
            match String::from_utf8(content) {
                Ok(text) => InspectedEntry::Text(text),
                Err(_) => InspectedEntry::Unsupported,
            }
        } else {
            InspectedEntry::Unsupported
        };
        if entries.insert(path.into(), entry).is_some() {
            return Err(StagingError::Git);
        }
    }
    check_source(source, base)?;
    Ok(entries)
}

fn oid(git: &Path, revision: &str) -> Result<String, StagingError> {
    let mut cmd = repo(git);
    cmd.args(["rev-parse", "--verify", revision]);
    parse_oid(run(cmd, None)?)
}

fn parse_oid(output: Vec<u8>) -> Result<String, StagingError> {
    let value = std::str::from_utf8(&output)
        .map_err(|_| StagingError::Git)?
        .trim_end_matches('\n');
    if value.len() != 40 || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(StagingError::Git);
    }
    Ok(value.into())
}

fn run(mut cmd: Command, input: Option<&[u8]>) -> Result<Vec<u8>, StagingError> {
    cmd.stderr(Stdio::null()).stdout(Stdio::piped());
    let mut child = cmd
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .spawn()
        .map_err(|_| StagingError::Git)?;
    let sent = input.map(|bytes| {
        child
            .stdin
            .take()
            .expect("piped Git stdin")
            .write_all(bytes)
    });
    let output = child.wait_with_output().map_err(|_| StagingError::Git)?;
    if !output.status.success() || sent.is_some_and(|result| result.is_err()) {
        return Err(StagingError::Git);
    }
    Ok(output.stdout)
}

fn encode(value: &impl Serialize) -> Result<Vec<u8>, StagingError> {
    serde_json::to_vec(value).map_err(|_| StagingError::Store)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn private_dir(path: &Path) -> Result<(), StagingError> {
    match DirBuilder::new().mode(0o700).create(path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if store(fs::symlink_metadata(path))?.is_dir() {
                Ok(())
            } else {
                Err(StagingError::Store)
            }
        }
        result => store(result),
    }
}

fn store<T>(result: io::Result<T>) -> Result<T, StagingError> {
    result.map_err(|_| StagingError::Store)
}

fn sync_dir(dir: &Path) -> Result<(), StagingError> {
    store(store(File::open(dir))?.sync_all())
}

fn sync_tree(dir: &Path) -> Result<(), StagingError> {
    for entry in store(fs::read_dir(dir))? {
        let entry = store(entry)?;
        let kind = store(entry.file_type())?;
        if kind.is_dir() {
            sync_tree(&entry.path())?;
        } else if kind.is_file() {
            sync_dir(&entry.path())?;
        } else {
            return Err(StagingError::Store);
        }
    }
    sync_dir(dir)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use autofactum_workflow_schema::{
        ArtifactError, ArtifactGuard, ArtifactPolicy, ByteEdit, IMPLEMENTATION_ARTIFACT_VERSION,
        ImplementationArtifact, InspectedArtifactBase, InspectedEntry, TextChange,
        prepare_implementation_artifact,
    };
    use std::{collections::BTreeMap, os::unix::fs::symlink};

    const REPOSITORY: &str = "fixture/repo";
    const NODE: &str = "implementation";
    const CRASH_ROOT: &str = "AUTOFACTUM_STAGING_TEST_CRASH_ROOT";

    struct FixtureGuard;

    impl ArtifactGuard for FixtureGuard {
        fn allows_repository(&self, repository: &str) -> bool {
            repository == REPOSITORY
        }

        fn allows_text_path(&self, _: &str, _: &str) -> bool {
            true
        }

        fn scan_bytes(&self, _: &[u8]) -> Result<(), ArtifactError> {
            Ok(())
        }
    }

    pub(super) fn source_git(path: &Path, args: &[&str]) -> Vec<u8> {
        let mut cmd = git_command();
        cmd.current_dir(path)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.test",
            ])
            .args(args);
        run(cmd, None).unwrap()
    }

    pub(super) fn fixture(root: &Path) {
        let source = root.join("source");
        private_dir(&source).unwrap();
        private_dir(&root.join("store")).unwrap();
        source_git(&source, &["init", "--template=", "--object-format=sha1"]);
        fs::write(source.join("a.rs"), "before\nkeep me\n").unwrap();
        fs::set_permissions(source.join("a.rs"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(source.join("b.ts"), "original\n").unwrap();
        fs::write(source.join("untouched.css"), b"\xff\r\n").unwrap();
        symlink("../outside", source.join("link")).unwrap();
        fs::write(root.join("outside"), "outside").unwrap();
        source_git(&source, &["add", "."]);
        source_git(&source, &["commit", "-qm", "fixture"]);
    }

    pub(super) fn run_id() -> RunId {
        RunId::from_uuid(uuid::Uuid::nil())
    }

    fn prepare(
        base: &str,
        changes: Vec<TextChange>,
        originals: &[(&str, &str)],
    ) -> PreparedImplementationArtifact {
        let entries = originals
            .iter()
            .map(|(path, text)| (path.to_string(), InspectedEntry::Text(text.to_string())))
            .collect::<BTreeMap<_, _>>();
        prepare_implementation_artifact(
            &ImplementationArtifact {
                api_version: IMPLEMENTATION_ARTIFACT_VERSION.into(),
                repository: REPOSITORY.into(),
                base_sha: base.into(),
                changes,
                review_artifacts: vec![],
            },
            &InspectedArtifactBase {
                repository: REPOSITORY,
                inspected_sha: base,
                live_sha: base,
                entries: &entries,
            },
            &ArtifactPolicy::default(),
            &FixtureGuard,
        )
        .unwrap()
    }

    pub(super) fn prepared(source: &Path) -> PreparedImplementationArtifact {
        let original = "before\nkeep me\n";
        prepare(
            &base(source),
            vec![
                TextChange::Patch {
                    path: "a.rs".into(),
                    original_sha256: hex(&Sha256::digest(original.as_bytes())),
                    edits: vec![ByteEdit {
                        start: 0,
                        end: 6,
                        expected: "before".into(),
                        replacement: "after".into(),
                    }],
                },
                TextChange::Replace {
                    path: "b.ts".into(),
                    content: "updated\n".into(),
                },
                TextChange::Add {
                    path: "styles/new.css".into(),
                    content: ".test {}\n".into(),
                },
            ],
            &[("a.rs", original), ("b.ts", "original\n")],
        )
    }

    fn base(source: &Path) -> String {
        parse_oid(source_git(source, &["rev-parse", "HEAD"])).unwrap()
    }

    pub(super) fn trusted(path: &Path) -> TrustedArtifactSource<'_> {
        TrustedArtifactSource {
            repository: REPOSITORY,
            local_repository: path,
        }
    }

    pub(crate) fn verified_frontend_fixture(tmp: &Path) -> VerifiedCandidate {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let source = tmp.join("source");
        let store_root = tmp.join("store");
        private_dir(&source).unwrap();
        private_dir(&store_root).unwrap();
        let archive = source_git(
            &repo_root,
            &[
                "archive",
                "363cf792425939954cd24e9c0a50b1823045a430",
                "frontend",
            ],
        );
        let mut tar = Command::new("/usr/bin/tar");
        tar.current_dir(&source).arg("-xf").arg("-");
        run(tar, Some(&archive)).unwrap();
        source_git(&source, &["init", "--template=", "--object-format=sha1"]);
        source_git(&source, &["add", "."]);
        source_git(&source, &["commit", "-qm", "fixture"]);
        let prepared = prepare(
            &base(&source),
            vec![TextChange::Add {
                path: "frontend/src/docker-preflight-fixture.ts".into(),
                content: "export const dockerPreflightFixture = true;\n".into(),
            }],
            &[],
        );
        let store = ArtifactStagingStore::open(&store_root).unwrap();
        store
            .stage(run_id(), NODE, &trusted(&source), &prepared)
            .unwrap();
        store.retrieve(run_id(), NODE, &prepared).unwrap()
    }

    #[test]
    #[ignore = "requires operator-owned Node fixture, offline cache, and pinned local Docker images"]
    fn verified_candidate_docker_preflight() {
        let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let tmp = tempfile::tempdir().unwrap();
        let verified = verified_frontend_fixture(tmp.path());
        let receipt = verified.git_dir().parent().unwrap().join("receipt.json");
        let receipt_pin = verified.docker_preflight_receipt_sha256().unwrap();
        assert_eq!(
            receipt_pin,
            hex(&Sha256::digest(fs::read(&receipt).unwrap()))
        );
        let adapter = || {
            let mut python = Command::new("/usr/bin/python3");
            python.arg(repo_root.join("scripts/preflight-candidate-docker.py"));
            python
        };
        for name in ["build", "browser"] {
            let mut profile_command = adapter();
            profile_command.args(["profile", name]);
            let profile: serde_json::Value =
                serde_json::from_slice(&run(profile_command, None).unwrap()).unwrap();
            let out = adapter()
                .args(["run", name, "--receipt"])
                .arg(&receipt)
                .args(["--receipt-sha256", &receipt_pin, "--profile-sha256"])
                .arg(profile["policySha256"].as_str().unwrap())
                .arg("--node-distribution")
                .arg(std::env::var_os("AUTOFACTUM_PREFLIGHT_NODE").unwrap())
                .arg("--cache-seed")
                .arg(std::env::var_os("AUTOFACTUM_PREFLIGHT_CACHE").unwrap())
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let evidence: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
            assert_eq!(evidence["profile"], profile);
            assert_eq!(
                evidence["candidate"]["tree_sha"],
                verified.receipt().tree_sha()
            );
            assert_eq!(evidence["receiptSha256"], receipt_pin);
            assert_eq!(evidence["status"], "passed");
            assert_eq!(evidence.get("browser").is_some(), name == "browser");
            println!("{}", evidence);
        }
    }

    #[test]
    #[ignore = "requires operator-owned Node fixture, offline cache, and pinned local Docker images"]
    fn offline_scheduler_real_docker() {
        use crate::offline_docker::*;
        let root = tempfile::tempdir().unwrap();
        let candidate = verified_frontend_fixture(root.path());
        for profile in [OfflineDockerProfile::Build, OfflineDockerProfile::Browser] {
            let slot = root.path().join(format!("{profile:?}"));
            private_dir(&slot).unwrap();
            let task = OfflineDockerTask {
                grant_id: uuid::Uuid::now_v7(),
                blueprint_sha256: &"a".repeat(64),
                test_node: "offline-frontend",
                profile,
            };
            let grant = OfflineDockerGrant::describe(&candidate, task).unwrap();
            let mut grant_file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(slot.join("grant.json"))
                .unwrap();
            grant_file
                .write_all(&serde_json::to_vec(&grant).unwrap())
                .unwrap();
            drop(grant_file);
            let scheduler = OfflineDockerScheduler::open(&slot).unwrap();
            assert_eq!(
                scheduler.reconcile(&candidate, task).unwrap(),
                OfflineDockerState::AwaitingOperator
            );
            let launch = || {
                Command::new("/usr/bin/python3")
                    .arg(
                        Path::new(env!("CARGO_MANIFEST_DIR"))
                            .join("../../scripts/run-offline-candidate-docker.py"),
                    )
                    .arg("--slot")
                    .arg(&slot)
                    .arg("--receipt")
                    .arg(candidate.git_dir().parent().unwrap().join("receipt.json"))
                    .arg("--node-distribution")
                    .arg(std::env::var_os("AUTOFACTUM_PREFLIGHT_NODE").unwrap())
                    .arg("--cache-seed")
                    .arg(std::env::var_os("AUTOFACTUM_PREFLIGHT_CACHE").unwrap())
                    .output()
                    .unwrap()
            };
            let out = launch();
            let result = slot.join("result.json");
            assert!(
                out.status.success(),
                "{profile:?}: {}; result exists: {}",
                String::from_utf8_lossy(&out.stderr),
                result.exists()
            );
            assert!(out.stdout.is_empty());
            assert_eq!(
                scheduler.reconcile(&candidate, task).unwrap(),
                OfflineDockerState::Passed
            );
            let reopened = OfflineDockerScheduler::open(&slot).unwrap();
            assert_eq!(
                reopened.reconcile(&candidate, task).unwrap(),
                OfflineDockerState::Passed
            );
            assert!(!launch().status.success());
            println!("{profile:?} passed and recovered after scheduler restart");
        }
    }

    fn children(dir: &Path) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect()
    }

    fn git_blob(candidate: &VerifiedCandidate, path: &str) -> Vec<u8> {
        let mut cmd = repo(candidate.git_dir());
        cmd.args(["show", &format!("{CANDIDATE}:{path}")]);
        run(cmd, None).unwrap()
    }

    #[test]
    fn review_diff_reconstructs_the_exact_candidate_tree() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        fixture(root);
        let source = root.join("source");
        let store = ArtifactStagingStore::open(&root.join("store")).unwrap();
        let candidate = store
            .stage(run_id(), NODE, &trusted(&source), &prepared(&source))
            .unwrap();
        let patch = candidate.review_diff().unwrap();
        let git = source.join(".git");
        let index = root.join("inspection-index");
        let command = |args: &[&str], input: Option<&[u8]>| {
            let mut cmd = repo(&git);
            cmd.env("GIT_INDEX_FILE", &index).args(args);
            run(cmd, input).unwrap()
        };
        command(&["read-tree", candidate.receipt().base_sha()], None);
        command(&["apply", "--cached", "--binary"], Some(patch.as_bytes()));
        let tree = parse_oid(command(&["write-tree"], None)).unwrap();
        assert_eq!(tree, candidate.receipt().tree_sha());
        assert!(source_git(&source, &["status", "--porcelain"]).is_empty());
    }

    #[test]
    fn restart_discards_first_write_and_reuses_published_receipt() {
        // Only the subprocess takes this branch; no Rust destructors run at
        // the fault point. Recovery happens through a new store instance.
        if let Some(root) = std::env::var_os(CRASH_ROOT).map(PathBuf::from) {
            let source = root.join("source");
            let store = ArtifactStagingStore::open(&root.join("store")).unwrap();
            store
                .stage_inner(
                    run_id(),
                    NODE,
                    &trusted(&source),
                    &prepared(&source),
                    || {
                        std::process::exit(71);
                    },
                )
                .unwrap();
            panic!("child did not reach fault injection");
        }

        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        fixture(root);
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "artifact_staging::tests::restart_discards_first_write_and_reuses_published_receipt",
            ])
            .env(CRASH_ROOT, root)
            .status()
            .unwrap();
        assert_eq!(status.code(), Some(71));
        let slots = children(&root.join("store"));
        assert_eq!(slots.len(), 1);
        let slot = &slots[0];
        let attempt = children(slot)
            .into_iter()
            .find(|path| path.is_dir())
            .unwrap();
        assert!(!slot.join("published").exists());
        assert!(!attempt.join("result/receipt.json").exists());
        assert_eq!(
            fs::read(attempt.join("checkout/a.rs")).unwrap(),
            b"after\nkeep me\n"
        );
        assert_eq!(
            fs::read(attempt.join("checkout/b.ts")).unwrap(),
            b"original\n"
        );
        assert!(!attempt.join("checkout/styles/new.css").exists());

        let source = root.join("source");
        let batch = prepared(&source);
        let store = ArtifactStagingStore::open(&root.join("store")).unwrap();
        let candidate = store
            .stage(run_id(), NODE, &trusted(&source), &batch)
            .unwrap();
        assert!(!attempt.exists());
        assert!(!slot.join("published/checkout").exists());
        assert_eq!(git_blob(&candidate, "a.rs"), b"after\nkeep me\n");
        assert_eq!(git_blob(&candidate, "b.ts"), b"updated\n");
        assert_eq!(git_blob(&candidate, "styles/new.css"), b".test {}\n");
        assert_eq!(git_blob(&candidate, "untouched.css"), b"\xff\r\n");
        assert_eq!(
            tree_entry(candidate.git_dir(), CANDIDATE, "a.rs")
                .unwrap()
                .unwrap()
                .0,
            "100755"
        );
        assert!(source_git(&source, &["status", "--porcelain"]).is_empty());
        assert_eq!(base(&source), candidate.receipt().base_sha());

        // Simulate a lost acknowledgement: the durable result is reusable even
        // without the original checkout, and no application occurs again.
        fs::remove_dir_all(&source).unwrap();
        let restarted = ArtifactStagingStore::open(&root.join("store")).unwrap();
        let recovered = restarted
            .stage_inner(run_id(), NODE, &trusted(&source), &batch, || {
                panic!("a published candidate must not be written again");
            })
            .unwrap();
        assert_eq!(recovered.receipt(), candidate.receipt());
        assert_eq!(recovered.git_dir(), candidate.git_dir());
        assert_eq!(children(slot).len(), 2);

        let wrong_tree = oid(candidate.git_dir(), &format!("{BASE}^{{tree}}")).unwrap();
        let mut cmd = repo(candidate.git_dir());
        cmd.args(["update-ref", CANDIDATE, &wrong_tree]);
        run(cmd, None).unwrap();
        assert_eq!(
            restarted
                .stage(run_id(), NODE, &trusted(&source), &batch)
                .unwrap_err(),
            StagingError::InvalidCandidate
        );
        assert_eq!(children(slot).len(), 2);
    }

    #[test]
    fn same_key_worker_cannot_reap_live_attempt() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        fixture(root);
        let source = root.join("source");
        let batch = prepared(&source);
        let store = ArtifactStagingStore::open(&root.join("store")).unwrap();
        let competing_store = ArtifactStagingStore::open(&root.join("store")).unwrap();
        let candidate = store
            .stage_inner(run_id(), NODE, &trusted(&source), &batch, || {
                assert_eq!(
                    competing_store
                        .stage(run_id(), NODE, &trusted(&source), &batch)
                        .unwrap_err(),
                    StagingError::Busy
                );
            })
            .unwrap();
        assert_eq!(git_blob(&candidate, "b.ts"), b"updated\n");
    }

    #[test]
    fn rechecks_all_targets_and_source_head_before_application() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        fixture(root);
        let source = root.join("source");
        let store = ArtifactStagingStore::open(&root.join("store")).unwrap();
        let original_base = base(&source);
        let make_changes = || {
            vec![
                TextChange::Add {
                    path: "first.txt".into(),
                    content: "first".into(),
                },
                TextChange::Replace {
                    path: "b.ts".into(),
                    content: "updated".into(),
                },
            ]
        };
        let invalid = [
            prepare(
                &original_base,
                make_changes(),
                &[("b.ts", "stale original")],
            ),
            prepare(
                &original_base,
                vec![TextChange::Add {
                    path: "link/outside.txt".into(),
                    content: "unsafe".into(),
                }],
                &[],
            ),
        ];
        for batch in &invalid {
            assert_eq!(
                store
                    .stage_inner(run_id(), NODE, &trusted(&source), batch, || {
                        panic!("no application may take place before all targets pass");
                    })
                    .unwrap_err(),
                StagingError::TargetMismatch,
            );
        }
        let batch = prepared(&source);
        assert_eq!(
            store
                .stage(
                    run_id(),
                    NODE,
                    &TrustedArtifactSource {
                        repository: "foreign/repo",
                        local_repository: &source,
                    },
                    &batch
                )
                .unwrap_err(),
            StagingError::RepositoryMismatch,
        );
        source_git(&source, &["commit", "--allow-empty", "-qm", "drift"]);
        assert_eq!(
            store
                .stage(run_id(), NODE, &trusted(&source), &batch)
                .unwrap_err(),
            StagingError::BaseMismatch,
        );
        assert!(
            children(&root.join("store"))
                .iter()
                .all(|slot| children(slot) == vec![slot.join("lock")])
        );
        assert_eq!(fs::read(root.join("outside")).unwrap(), b"outside");
        assert!(source_git(&source, &["status", "--porcelain"]).is_empty());
    }
}

#[cfg(test)]
mod handoff_tests {
    use super::{tests::*, *};
    use autofactum_github_adapter::GithubPullRequestResult;
    use std::cell::Cell;

    fn setup(root: &Path) -> VerifiedCandidate {
        fixture(root);
        let source = root.join("source");
        source_git(&source, &["rm", "link"]);
        source_git(&source, &["commit", "-qm", "regular-files-only"]);
        setup_existing(root)
    }

    fn setup_existing(root: &Path) -> VerifiedCandidate {
        let source = root.join("source");
        ArtifactStagingStore::open(&root.join("store"))
            .unwrap()
            .stage(
                run_id(),
                "implementation",
                &trusted(&source),
                &prepared(&source),
            )
            .unwrap()
    }

    mod evidence_tests;

    fn runner_bundle(script: &str) -> crate::WorkflowBundle {
        let workflow = serde_json::json!({
            "apiVersion": "autofactum.dev/v1alpha1",
            "kind": "Workflow",
            "metadata": {"name": "candidate-test"},
            "spec": {
                "inputs": {"repository": {"type": "string", "required": true}},
                "nodes": [
                    {"id": "implementation", "machine": "openclaw.a2a", "prompt": {"inline": "fixture"},
                     "output": {"schema": {"inline": {"type": "object"}}}},
                    {"id": "test", "machine": "script.shell", "needs": ["implementation"],
                     "script": {"source": {"inline": script}}, "timeoutSeconds": 2,
                     "output": {"schema": {"inline": {"type": "object", "required": ["status"],
                          "properties": {"status": {"const": "passed"}}}}}}
                ]
            }
        });
        crate::WorkflowBundle::parse(
            &workflow.to_string(),
            Default::default(),
            crate::WorkflowSource {
                repository: "fixture/workflows".into(),
                commit: "c".repeat(40),
                path: "test.yaml".into(),
            },
        )
        .unwrap()
    }

    fn candidate_token(root: &Path) -> PathBuf {
        let path = root.join("candidate-token");
        fs::write(&path, "a".repeat(64)).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        path
    }

    async fn runner_address(token: Option<&Path>) -> String {
        let credential =
            token.map(|path| autofactum_script_runner::CandidateCredential::load(path).unwrap());
        let app = autofactum_script_runner::router(credential).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        format!("http://{address}")
    }

    async fn run_candidate(
        root: &Path,
        address: &str,
        candidate: VerifiedCandidate,
        script: &str,
    ) -> Result<(serde_json::Value, CandidateTestReceipt), crate::HarnessError> {
        let database = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://nobody@127.0.0.1:1/no-database")
            .unwrap();
        let harness = crate::Harness::new(
            autofactum_storage::PgRunRepository::new(database),
            root,
            "http://factory.invalid".into(),
            address.into(),
        )
        .unwrap()
        .with_candidate_runner(address, &root.join("candidate-token"))
        .unwrap();
        harness
            .test_verified_candidate_local(
                candidate,
                root,
                crate::LocalCandidateTest {
                    run_id: run_id(),
                    bundle: &runner_bundle(script),
                    test_node: "test",
                    input: &serde_json::json!({"repository": "fixture/repo"}),
                    resolved: &serde_json::json!({"fixture": true}),
                },
            )
            .await
    }

    #[tokio::test]
    async fn candidate_test_never_falls_back_to_legacy_runner() {
        let root = tempfile::tempdir().unwrap();
        candidate_token(root.path());
        let address = runner_address(None).await;
        let candidate = setup(root.path());
        assert!(matches!(
            run_candidate(
                root.path(),
                &address,
                candidate,
                r#"printf '{"status":"passed"}'"#
            )
            .await,
            Err(crate::HarnessError::Candidate(HandoffError::TestFailed))
        ));
        let legacy = reqwest::Client::new()
            .post(format!("{address}/execute"))
            .json(&serde_json::json!({
                "machine": "script.shell", "script": "printf true", "args": [],
                "timeout_seconds": 2, "input": null
            }))
            .send()
            .await
            .unwrap();
        assert!(legacy.status().is_success());
        assert_eq!(
            legacy.json::<serde_json::Value>().await.unwrap()["output"],
            true
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires a local bubblewrap installation and Linux namespaces"]
    async fn candidate_harness_and_namespace_runner() {
        let root = tempfile::tempdir().unwrap();
        let token = candidate_token(root.path());
        let address = runner_address(Some(&token)).await;
        let candidate = setup(root.path());
        let script = format!(
            r#"
set -eu
test -z "${{AUTOFACUM_CANDIDATE_RUNNER_TOKEN_FILE+x}}"
python3 - <<'PYTHON'
import resource
for kind, expected in [(resource.RLIMIT_AS, 268435456),
                       (resource.RLIMIT_FSIZE, 33554432),
                       (resource.RLIMIT_NOFILE, 128),
                       (resource.RLIMIT_CPU, 300),
                       (resource.RLIMIT_CORE, 0)]:
    assert resource.getrlimit(kind) == (expected, expected)
PYTHON
test ! -e '{root}/candidate-token'
test "$AUTOFACUM_SOURCE_DIR" = /source
test "$PWD" = "$AUTOFACUM_BUILD_DIR"
test -x /source/a.rs
printf 'after\nkeep me\n' > expected
cmp expected /source/a.rs
printf '\377\r\n' > expected-binary
cmp expected-binary /source/untouched.css
test "$(cat /source/styles/new.css)" = '.test {{}}'
test ! -e /source/.git
test ! -e '{root}/outside'
test ! -e '{root}/store'
if ( printf corrupt > /source/a.rs ) || ( touch /source/generated ); then exit 3; fi
if python3 -c 'import socket; socket.create_connection(("127.0.0.1", {port}), 0.25)'; then exit 4; fi
sleep 30 >/dev/null 2>&1 </dev/null &
printf '{{"status":"passed"}}'
"#,
            root = root.path().display(),
            port = address.rsplit_once(':').unwrap().1
        );
        let (output, receipt) = run_candidate(root.path(), &address, candidate, &script)
            .await
            .unwrap();
        assert_eq!(output["status"], "passed");
        let candidate = setup_existing(root.path());
        let action = candidate.plan_pull_request(&receipt, metadata()).unwrap();
        assert_eq!(action.candidate(), candidate.receipt());
        for script in [
            "exit 1",
            "printf '{}'",
            "sleep 30",
            "head -c 1048577 /dev/zero",
        ] {
            assert!(
                matches!(
                    run_candidate(root.path(), &address, setup_existing(root.path()), script).await,
                    Err(crate::HarnessError::Candidate(HandoffError::TestFailed))
                ),
                "{script} should not yield a test receipt"
            );
        }
        let candidate = setup_existing(root.path());
        fs::write(candidate.git_dir.with_file_name("receipt.json"), "{}").unwrap();
        assert!(matches!(
            run_candidate(root.path(), &address, candidate, &script).await,
            Err(crate::HarnessError::Candidate(HandoffError::Staging(
                StagingError::InvalidCandidate
            )))
        ));
    }

    fn metadata() -> ArtifactPrMetadata<'static> {
        ArtifactPrMetadata {
            node_id: "open-pr",
            base_branch: "main",
            title: "Fixture",
            commit_message: "Implement fixture",
            body: "Fixture PR",
        }
    }

    fn tested(candidate: &VerifiedCandidate, root: &Path) -> CandidateTestReceipt {
        candidate
            .test_in(root, "test", |checkout| {
                assert_eq!(
                    fs::read(checkout.join("a.rs")).unwrap(),
                    b"after\nkeep me\n"
                );
                assert_eq!(
                    fs::read(checkout.join("untouched.css")).unwrap(),
                    b"\xff\r\n"
                );
                assert_eq!(
                    fs::read(checkout.join("styles/new.css")).unwrap(),
                    b".test {}\n"
                );
                assert_eq!(
                    fs::metadata(checkout.join("a.rs"))
                        .unwrap()
                        .permissions()
                        .mode()
                        & 0o777,
                    0o755
                );
                assert!(!checkout.join(".git").exists());
                Ok([3; 32])
            })
            .unwrap()
    }

    #[test]
    fn handoff_rejects_failed_tests_checkout_drift_and_foreign_receipts() {
        let root = tempfile::tempdir().unwrap();
        let candidate = setup(root.path());
        assert_eq!(
            candidate.test_in(root.path(), "test", |_| Err(HandoffError::TestFailed)),
            Err(HandoffError::TestFailed)
        );
        for change in ["modify", "add", "delete", "symlink", "mode"] {
            let outcome = candidate.test_in(root.path(), "test", |checkout| {
                let file = checkout.join("b.ts");
                match change {
                    "modify" => fs::write(&file, b"drift").unwrap(),
                    "add" => fs::write(checkout.join("extra"), b"extra").unwrap(),
                    "delete" => fs::remove_file(file).unwrap(),
                    "symlink" => {
                        fs::remove_file(&file).unwrap();
                        std::os::unix::fs::symlink("a.rs", file).unwrap();
                    }
                    "mode" => {
                        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap()
                    }
                    _ => unreachable!(),
                }
                Ok([3; 32])
            });
            assert_eq!(outcome, Err(HandoffError::CheckoutDrift));
        }
        let receipt = tested(&candidate, root.path());
        let source = root.path().join("source");
        let foreign = ArtifactStagingStore::open(&root.path().join("store"))
            .unwrap()
            .stage(
                RunId::from_uuid(uuid::Uuid::now_v7()),
                "implementation",
                &trusted(&source),
                &prepared(&source),
            )
            .unwrap();
        assert_eq!(candidate.receipt().tree_sha(), foreign.receipt().tree_sha());
        assert_eq!(
            foreign.plan_pull_request(&receipt, metadata()).unwrap_err(),
            HandoffError::TestMismatch
        );
    }

    struct FakeProvider {
        submissions: Cell<usize>,
        state: Cell<&'static str>,
        publish_on_attempt: bool,
    }

    impl ArtifactPrProvider for FakeProvider {
        async fn observe(
            &self,
            action: &ArtifactPullRequest,
        ) -> Result<ArtifactPrObservation, HandoffError> {
            let parent_sha = action.candidate().base_sha().into();
            let sha = "a".repeat(40);
            match self.state.get() {
                "absent" => Ok(ArtifactPrObservation::Absent {
                    base_sha: parent_sha,
                }),
                "advanced-base" => Ok(ArtifactPrObservation::Absent { base_sha: sha }),
                "partial" => Ok(ArtifactPrObservation::Conflict),
                "outage" => Err(HandoffError::Unresolved),
                state => Ok(ArtifactPrObservation::Present {
                    branch_head: sha.clone(),
                    parent_sha,
                    tree_sha: if state == "wrong-tree" {
                        "b".repeat(40)
                    } else {
                        action.candidate().tree_sha().into()
                    },
                    action_digest: if state == "foreign-lineage" {
                        [0; 32]
                    } else {
                        action.approval_digest()
                    },
                    base_branch: action.plan().base_branch.clone(),
                    result: Box::new(GithubPullRequestResult {
                        repository: action.plan().repository.clone(),
                        branch: action.plan().head_branch.clone(),
                        commit_sha: sha,
                        pull_request_number: 42,
                        pull_request_url: "https://example.test/fixture/repo/pull/42".into(),
                        provider_request_ids: vec![],
                    }),
                }),
            }
        }

        async fn submit_once(&self, _: &ArtifactPullRequest) -> Result<(), HandoffError> {
            self.submissions.set(self.submissions.get() + 1);
            if self.publish_on_attempt {
                self.state.set("published");
            }
            Err(HandoffError::Unresolved)
        }
    }

    #[tokio::test]
    async fn contract_rejections_never_stage_or_reach_the_pr_provider() {
        use autofactum_workflow_schema::{
            ArtifactError, ArtifactGuard, ArtifactPolicy, ByteEdit,
            IMPLEMENTATION_ARTIFACT_VERSION, ImplementationArtifact, InspectedArtifactBase,
            InspectedEntry, TextChange, prepare_implementation_artifact,
        };
        use std::collections::BTreeMap;

        struct Guard;
        impl ArtifactGuard for Guard {
            fn allows_repository(&self, repository: &str) -> bool {
                repository == "fixture/repo"
            }
            fn allows_text_path(&self, _: &str, path: &str) -> bool {
                !path.starts_with("private/")
            }
            fn scan_bytes(&self, bytes: &[u8]) -> Result<(), ArtifactError> {
                if bytes.windows(14).any(|part| part == b"fixture-secret") {
                    Err(ArtifactError::SecretDetected)
                } else {
                    Ok(())
                }
            }
        }

        let root = tempfile::tempdir().unwrap();
        fixture(root.path());
        let source = root.path().join("source");
        let original = fs::read_to_string(source.join("a.rs")).unwrap();
        assert!(
            fs::symlink_metadata(source.join("link"))
                .unwrap()
                .is_symlink()
        );
        let entries = BTreeMap::from([
            ("a.rs".into(), InspectedEntry::Text(original.clone())),
            ("b.ts".into(), InspectedEntry::Text("original\n".into())),
            ("untouched.css".into(), InspectedEntry::Unsupported),
            ("link".into(), InspectedEntry::Unsupported),
        ]);
        let pinned = parse_oid(source_git(&source, &["rev-parse", "HEAD"])).unwrap();
        // An empty commit preserves the original blobs and edit applicability.
        source_git(&source, &["commit", "--allow-empty", "-qm", "drift"]);
        let advanced = parse_oid(source_git(&source, &["rev-parse", "HEAD"])).unwrap();
        let edit = |start, end, expected: &str| ByteEdit {
            start,
            end,
            expected: expected.into(),
            replacement: "after".into(),
        };
        let patch = |edits| TextChange::Patch {
            path: "a.rs".into(),
            original_sha256: hex(&Sha256::digest(original.as_bytes())),
            edits,
        };
        let add = |path: &str, content: &str| TextChange::Add {
            path: path.into(),
            content: content.into(),
        };
        let patch_case = || patch(vec![edit(0, 6, "before")]);
        let cases = [
            (
                patch_case(),
                &advanced,
                "fixture/repo",
                ArtifactError::BaseDrift,
            ),
            (
                patch(vec![edit(0, 6, "before"), edit(5, 6, "e")]),
                &pinned,
                "fixture/repo",
                ArtifactError::OverlappingEdit,
            ),
            (
                patch(vec![edit(0, 6, "before"), edit(5, 4, "")]),
                &pinned,
                "fixture/repo",
                ArtifactError::MalformedPatch,
            ),
            (
                patch(vec![edit(0, 6, "wrong!")]),
                &pinned,
                "fixture/repo",
                ArtifactError::SourceMismatch,
            ),
            (
                patch_case(),
                &pinned,
                "foreign/repo",
                ArtifactError::PolicyDenied,
            ),
            (
                add("private/file", ""),
                &pinned,
                "fixture/repo",
                ArtifactError::PolicyDenied,
            ),
            (
                add("../outside", ""),
                &pinned,
                "fixture/repo",
                ArtifactError::InvalidPath,
            ),
            (
                add("link/child", ""),
                &pinned,
                "fixture/repo",
                ArtifactError::InvalidPath,
            ),
            (
                add("large", &"x".repeat(60)),
                &pinned,
                "fixture/repo",
                ArtifactError::SizeExceeded,
            ),
            (
                add("second.txt", "fixture-secret"),
                &pinned,
                "fixture/repo",
                ArtifactError::SecretDetected,
            ),
        ];
        let store_root = root.path().join("store");
        let store = ArtifactStagingStore::open(&store_root).unwrap();
        let provider = FakeProvider {
            submissions: Cell::new(0),
            state: Cell::new("absent"),
            publish_on_attempt: true,
        };
        for (change, live_sha, repository, reason) in cases {
            let artifact = ImplementationArtifact {
                api_version: IMPLEMENTATION_ARTIFACT_VERSION.into(),
                repository: repository.into(),
                base_sha: pinned.clone(),
                changes: vec![add("first.txt", "safe"), change],
                review_artifacts: vec![],
            };
            let wire = serde_json::to_vec(&artifact).unwrap();
            let artifact = ImplementationArtifact::from_json(&wire, 4096).unwrap();
            let result = prepare_implementation_artifact(
                &artifact,
                &InspectedArtifactBase {
                    repository: "fixture/repo",
                    inspected_sha: &pinned,
                    live_sha,
                    entries: &entries,
                },
                &ArtifactPolicy {
                    max_total_bytes: 63,
                    ..ArtifactPolicy::default()
                },
                &Guard,
            );
            match result {
                Err(error) => {
                    assert_eq!(error, reason);
                    let diagnostics = format!("{} {error:?} {error}", error.code());
                    for payload in [
                        "first.txt",
                        "../outside",
                        "link/child",
                        "foreign/repo",
                        "fixture-secret",
                        "wrong!",
                    ] {
                        assert!(!diagnostics.contains(payload));
                    }
                }
                Ok(prepared) => {
                    // Exercise the normal downstream interfaces if preflight ever
                    // accepts a rejected fixture. No real provider is configured.
                    let candidate = store
                        .stage(run_id(), "implementation", &trusted(&source), &prepared)
                        .unwrap();
                    let test = candidate
                        .test_in(root.path(), "test", |_| Ok([3; 32]))
                        .unwrap();
                    let action = candidate.plan_pull_request(&test, metadata()).unwrap();
                    let _ = candidate
                        .submit_pull_request(&action, &action.approval_digest(), &provider)
                        .await;
                    panic!("preflight accepted a rejected batch");
                }
            }
            assert!(fs::read_dir(&store_root).unwrap().next().is_none());
            assert_eq!(provider.submissions.get(), 0);
            assert_eq!(provider.state.get(), "absent");
            assert!(source_git(&source, &["status", "--porcelain"]).is_empty());
            assert_eq!(fs::read(root.path().join("outside")).unwrap(), b"outside");
        }
    }

    #[tokio::test]
    async fn handoff_recovers_lost_ack_and_never_submits_twice() {
        let root = tempfile::tempdir().unwrap();
        let candidate = setup(root.path());
        let receipt = tested(&candidate, root.path());
        let action = candidate.plan_pull_request(&receipt, metadata()).unwrap();
        assert_eq!(
            action
                .plan()
                .files
                .iter()
                .map(|f| f.path.as_str())
                .collect::<Vec<_>>(),
            ["a.rs", "b.ts", "styles/new.css"]
        );
        assert_eq!(action.plan().files[0].content, "after\nkeep me\n");
        assert_eq!(action.modes()["a.rs"], "100755");
        let approval = action.approval_digest();
        let provider = FakeProvider {
            submissions: Cell::new(0),
            state: Cell::new("absent"),
            publish_on_attempt: true,
        };
        assert_eq!(
            candidate
                .submit_pull_request(&action, &[0; 32], &provider)
                .await,
            Err(HandoffError::ApprovalMismatch)
        );
        assert_eq!(provider.submissions.get(), 0);
        assert_eq!(
            candidate
                .submit_pull_request(&action, &approval, &provider)
                .await,
            Err(HandoffError::Unresolved)
        );
        assert_eq!(provider.submissions.get(), 1);
        drop(candidate);
        let source = root.path().join("source");
        let restarted = ArtifactStagingStore::open(&root.path().join("store"))
            .unwrap()
            .stage(
                run_id(),
                "implementation",
                &trusted(&source),
                &prepared(&source),
            )
            .unwrap();
        let receipt = serde_json::from_slice(&serde_json::to_vec(&receipt).unwrap()).unwrap();
        let action = restarted.plan_pull_request(&receipt, metadata()).unwrap();
        assert_eq!(action.approval_digest(), approval);
        assert_eq!(
            restarted
                .submit_pull_request(&action, &approval, &provider)
                .await
                .unwrap()
                .pull_request_number,
            42
        );
        let changed = restarted
            .plan_pull_request(
                &receipt,
                ArtifactPrMetadata {
                    title: "Changed after first intent",
                    ..metadata()
                },
            )
            .unwrap();
        assert_eq!(
            restarted
                .submit_pull_request(&changed, &changed.approval_digest(), &provider)
                .await,
            Err(HandoffError::Unresolved)
        );
        for state in ["foreign-lineage", "wrong-tree", "partial"] {
            provider.state.set(state);
            assert_eq!(
                restarted
                    .submit_pull_request(&action, &approval, &provider)
                    .await,
                Err(HandoffError::RemoteDrift)
            );
        }
        for state in ["absent", "outage"] {
            provider.state.set(state);
            assert_eq!(
                restarted
                    .submit_pull_request(&action, &approval, &provider)
                    .await,
                Err(HandoffError::Unresolved)
            );
        }
        assert_eq!(provider.submissions.get(), 1);
    }

    #[tokio::test]
    async fn handoff_blocks_base_and_published_tree_drift_before_submission() {
        let root = tempfile::tempdir().unwrap();
        let candidate = setup(root.path());
        let receipt = tested(&candidate, root.path());
        let action = candidate.plan_pull_request(&receipt, metadata()).unwrap();
        let provider = FakeProvider {
            submissions: Cell::new(0),
            state: Cell::new("advanced-base"),
            publish_on_attempt: false,
        };
        let digest = action.approval_digest();
        assert_eq!(
            candidate
                .submit_pull_request(&action, &digest, &provider)
                .await,
            Err(HandoffError::RemoteDrift)
        );
        provider.state.set("absent");
        let mut git = repo(candidate.git_dir());
        git.args(["update-ref", CANDIDATE, &format!("{BASE}^{{tree}}")]);
        run(git, None).unwrap();
        assert_eq!(
            candidate
                .plan_pull_request(&receipt, metadata())
                .unwrap_err(),
            HandoffError::Staging(StagingError::InvalidCandidate)
        );
        assert_eq!(
            candidate
                .submit_pull_request(&action, &digest, &provider)
                .await,
            Err(HandoffError::Staging(StagingError::InvalidCandidate))
        );
        assert_eq!(provider.submissions.get(), 0);
    }
}
