use std::collections::{BTreeMap, BTreeSet};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

pub const IMPLEMENTATION_ARTIFACT_VERSION: &str = "autofactum.dev/implementation-artifact/v1alpha1";

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ImplementationArtifact {
    pub api_version: String,
    pub repository: String,
    pub base_sha: String,
    pub changes: Vec<TextChange>,
    #[serde(default)]
    pub review_artifacts: Vec<ReviewArtifact>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum TextChange {
    Add {
        path: String,
        content: String,
    },
    Replace {
        path: String,
        content: String,
    },
    Patch {
        path: String,
        original_sha256: String,
        edits: Vec<ByteEdit>,
    },
}

impl TextChange {
    fn path(&self) -> &str {
        match self {
            Self::Add { path, .. } | Self::Replace { path, .. } | Self::Patch { path, .. } => path,
        }
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ByteEdit {
    pub start: usize,
    pub end: usize,
    pub expected: String,
    pub replacement: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ReviewArtifact {
    pub name: String,
    pub media_type: String,
    pub size_bytes: usize,
    pub sha256: String,
    pub content_base64: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactPolicy {
    pub max_changes: usize,
    pub max_edits_per_file: usize,
    pub max_review_artifacts: usize,
    pub max_text_bytes: usize,
    pub max_binary_bytes: usize,
    pub max_total_bytes: usize,
}

impl Default for ArtifactPolicy {
    fn default() -> Self {
        Self {
            max_changes: 128,
            max_edits_per_file: 256,
            max_review_artifacts: 16,
            max_text_bytes: 1024 * 1024,
            max_binary_bytes: 5 * 1024 * 1024,
            max_total_bytes: 16 * 1024 * 1024,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct PreparedImplementationArtifact {
    repository: String,
    base_sha: String,
    manifest_sha256: [u8; 32],
    changed_files: BTreeMap<String, String>,
    original_digests: BTreeMap<String, Option<[u8; 32]>>,
    review_artifacts: Vec<ValidatedReviewArtifact>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ValidatedReviewArtifact {
    name: String,
    media_type: String,
    sha256: [u8; 32],
    bytes: Vec<u8>,
}

impl PreparedImplementationArtifact {
    pub fn repository(&self) -> &str {
        &self.repository
    }

    pub fn base_sha(&self) -> &str {
        &self.base_sha
    }

    pub fn manifest_sha256(&self) -> &[u8; 32] {
        &self.manifest_sha256
    }

    pub fn changed_files(&self) -> &BTreeMap<String, String> {
        &self.changed_files
    }

    /// A missing digest denotes an addition; otherwise recheck these exact inspected bytes.
    pub fn original_digests(&self) -> &BTreeMap<String, Option<[u8; 32]>> {
        &self.original_digests
    }

    pub fn review_artifacts(&self) -> &[ValidatedReviewArtifact] {
        &self.review_artifacts
    }
}

impl ValidatedReviewArtifact {
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn media_type(&self) -> &str {
        &self.media_type
    }

    pub fn sha256(&self) -> &[u8; 32] {
        &self.sha256
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum ArtifactError {
    #[error("implementation artifact version is unsupported")]
    UnsupportedVersion,
    #[error("implementation artifact JSON is malformed")]
    MalformedManifest,
    #[error("repository is invalid")]
    InvalidRepository,
    #[error("base revision is invalid")]
    InvalidBaseSha,
    #[error("inspected base revision no longer matches")]
    BaseDrift,
    #[error("at least one text change is required")]
    EmptyChanges,
    #[error("artifact count exceeds policy")]
    TooManyArtifacts,
    #[error("artifact path is invalid")]
    InvalidPath,
    #[error("artifact paths must be unique")]
    DuplicatePath,
    #[error("artifact exceeds size policy")]
    SizeExceeded,
    #[error("addition targets an existing path")]
    ExistingPath,
    #[error("change targets a missing path")]
    MissingPath,
    #[error("patch is malformed or does not match the inspected source")]
    MalformedPatch,
    #[error("patch contains overlapping hunks")]
    OverlappingEdit,
    #[error("artifact contains secret material")]
    SecretDetected,
    #[error("binary artifact type is not approved")]
    BinaryRejected,
    #[error("repository policy denies the target")]
    PolicyDenied,
    #[error("artifact scanner is unavailable")]
    ScannerUnavailable,
    #[error("patch source does not match the inspected bytes")]
    SourceMismatch,
    #[error("artifact digest does not match its content")]
    DigestMismatch,
}

impl ArtifactError {
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::UnsupportedVersion => "unsupported_version",
            Self::MalformedManifest => "malformed_manifest",
            Self::InvalidRepository => "invalid_repository",
            Self::InvalidBaseSha => "invalid_base_sha",
            Self::BaseDrift => "base_drift",
            Self::EmptyChanges => "empty_changes",
            Self::TooManyArtifacts => "too_many_artifacts",
            Self::InvalidPath => "invalid_path",
            Self::DuplicatePath => "duplicate_path",
            Self::SizeExceeded => "size_exceeded",
            Self::ExistingPath => "existing_path",
            Self::MissingPath => "missing_path",
            Self::MalformedPatch => "malformed_patch",
            Self::OverlappingEdit => "overlapping_edit",
            Self::SecretDetected => "secret_detected",
            Self::BinaryRejected => "binary_rejected",
            Self::PolicyDenied => "policy_denied",
            Self::ScannerUnavailable => "scanner_unavailable",
            Self::SourceMismatch => "source_mismatch",
            Self::DigestMismatch => "digest_mismatch",
        }
    }
}

/// Legacy full-content records are adapted using server-owned inspection identity,
/// not an identity taken from the model output. The wire format is unchanged.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyTextChange {
    pub path: String,
    pub change_type: LegacyChangeType,
    pub content: String,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LegacyChangeType {
    Added,
    Modified,
}

impl ImplementationArtifact {
    /// Decode a body already read under the caller's transport limit. The wire
    /// cap includes JSON and base64 overhead; preflight separately bounds payloads.
    /// Do not log parser errors, which may include untrusted input.
    pub fn from_json(body: &[u8], max_wire_bytes: usize) -> Result<Self, ArtifactError> {
        if body.len() > max_wire_bytes {
            return Err(ArtifactError::SizeExceeded);
        }
        let artifact: Self =
            serde_json::from_slice(body).map_err(|_| ArtifactError::MalformedManifest)?;
        if artifact.api_version != IMPLEMENTATION_ARTIFACT_VERSION {
            return Err(ArtifactError::UnsupportedVersion);
        }
        Ok(artifact)
    }

    #[must_use]
    pub fn from_legacy(base: &InspectedArtifactBase<'_>, files: Vec<LegacyTextChange>) -> Self {
        Self {
            api_version: IMPLEMENTATION_ARTIFACT_VERSION.into(),
            repository: base.repository.into(),
            base_sha: base.inspected_sha.into(),
            changes: files
                .into_iter()
                .map(|file| match file.change_type {
                    LegacyChangeType::Added => TextChange::Add {
                        path: file.path,
                        content: file.content,
                    },
                    LegacyChangeType::Modified => TextChange::Replace {
                        path: file.path,
                        content: file.content,
                    },
                })
                .collect(),
            review_artifacts: Vec::new(),
        }
    }
}

/// All entries must come from a complete, trusted inspection of the exact Git tree.
/// A symlink, submodule, or other unsupported blob must not be flattened into text.
pub struct InspectedArtifactBase<'a> {
    pub repository: &'a str,
    pub inspected_sha: &'a str,
    pub live_sha: &'a str,
    pub entries: &'a BTreeMap<String, InspectedEntry>,
}

pub enum InspectedEntry {
    Text(String),
    Unsupported,
}

/// The caller supplies trusted repository/path policy and scanning. Evidence is
/// denied unless an implementation explicitly authorizes it and verifies bounded
/// decoding, metadata and visible text. No magic-byte-only acceptance is possible.
pub trait ArtifactGuard {
    fn allows_repository(&self, repository: &str) -> bool;
    fn allows_text_path(&self, repository: &str, path: &str) -> bool;
    fn allows_review_artifact(&self, _repository: &str, _name: &str) -> bool {
        false
    }
    /// Scan paths, UTF-8 payloads, and raw evidence bytes for secrets.
    fn scan_bytes(&self, bytes: &[u8]) -> Result<(), ArtifactError>;
    fn validate_and_scan_image(
        &self,
        _image: &ValidatedReviewArtifact,
    ) -> Result<(), ArtifactError> {
        Err(ArtifactError::ScannerUnavailable)
    }
}

/// Preflight only. Nothing is applied, staged, or published by this function.
/// A caller must materialize and reverify the prepared result in isolation.
pub fn prepare_implementation_artifact(
    artifact: &ImplementationArtifact,
    base: &InspectedArtifactBase<'_>,
    policy: &ArtifactPolicy,
    guard: &impl ArtifactGuard,
) -> Result<PreparedImplementationArtifact, ArtifactError> {
    validate_envelope(artifact, base, policy, guard)?;
    let mut input_bytes = 0;
    let mut output_bytes = 0;
    let mut changed_files = BTreeMap::new();
    let mut original_digests = BTreeMap::new();
    let mut paths = BTreeSet::new();
    for change in &artifact.changes {
        let path = change.path();
        validate_path(path)?;
        if !paths.insert(path) {
            return Err(ArtifactError::DuplicatePath);
        }
        if !guard.allows_text_path(base.repository, path) {
            return Err(ArtifactError::PolicyDenied);
        }
        if path
            .match_indices('/')
            .any(|(end, _)| base.entries.contains_key(&path[..end]))
            || has_descendant(base.entries, path)
        {
            return Err(ArtifactError::InvalidPath);
        }
        let existing = base.entries.get(path);
        if matches!(existing, Some(InspectedEntry::Unsupported)) {
            return Err(ArtifactError::InvalidPath);
        }
        let content = match change {
            TextChange::Add { content, .. } | TextChange::Replace { content, .. } => {
                match (change, existing) {
                    (TextChange::Add { .. }, Some(_)) => return Err(ArtifactError::ExistingPath),
                    (TextChange::Replace { .. }, None) => return Err(ArtifactError::MissingPath),
                    _ => {}
                }
                bounded_text(content, policy.max_text_bytes)?;
                add_size(&mut input_bytes, content.len(), policy.max_total_bytes)?;
                content.clone()
            }
            TextChange::Patch {
                original_sha256,
                edits,
                ..
            } => {
                let Some(InspectedEntry::Text(original)) = existing else {
                    return Err(ArtifactError::MissingPath);
                };
                bounded_text(original, policy.max_text_bytes)?;
                if parse_digest(original_sha256)? != digest(original.as_bytes()) {
                    return Err(ArtifactError::SourceMismatch);
                }
                apply_edits(original, edits, policy, guard, &mut input_bytes)?
            }
        };
        add_size(&mut output_bytes, content.len(), policy.max_total_bytes)?;
        guard.scan_bytes(path.as_bytes())?;
        guard.scan_bytes(content.as_bytes())?;
        original_digests.insert(
            path.to_owned(),
            match existing {
                Some(InspectedEntry::Text(original)) => Some(digest(original.as_bytes())),
                _ => None,
            },
        );
        changed_files.insert(path.to_owned(), content);
    }
    for path in &paths {
        if path
            .match_indices('/')
            .any(|(end, _)| paths.contains(&path[..end]))
        {
            return Err(ArtifactError::InvalidPath);
        }
    }

    let mut names = BTreeSet::new();
    let mut review_artifacts = Vec::new();
    for review in &artifact.review_artifacts {
        validate_path(&review.name)?;
        if !names.insert(&review.name) {
            return Err(ArtifactError::DuplicatePath);
        }
        if !guard.allows_review_artifact(base.repository, &review.name) {
            return Err(ArtifactError::PolicyDenied);
        }
        let encoded_len = policy.max_binary_bytes.div_ceil(3).saturating_mul(4);
        if review.size_bytes > policy.max_binary_bytes || review.content_base64.len() > encoded_len
        {
            return Err(ArtifactError::SizeExceeded);
        }
        let bytes = STANDARD
            .decode(&review.content_base64)
            .map_err(|_| ArtifactError::BinaryRejected)?;
        if bytes.len() > policy.max_binary_bytes {
            return Err(ArtifactError::SizeExceeded);
        }
        if bytes.len() != review.size_bytes {
            return Err(ArtifactError::DigestMismatch);
        }
        add_size(&mut input_bytes, bytes.len(), policy.max_total_bytes)?;
        add_size(&mut output_bytes, bytes.len(), policy.max_total_bytes)?;
        if !matches!(review.media_type.as_str(), "image/png" | "image/webp") {
            return Err(ArtifactError::BinaryRejected);
        }
        let sha256 = digest(&bytes);
        if sha256 != parse_digest(&review.sha256)? {
            return Err(ArtifactError::DigestMismatch);
        }
        let image = ValidatedReviewArtifact {
            name: review.name.clone(),
            media_type: review.media_type.clone(),
            sha256,
            bytes,
        };
        scan_review_image(&image, guard)?;
        review_artifacts.push(image);
    }

    Ok(PreparedImplementationArtifact {
        repository: base.repository.into(),
        base_sha: base.inspected_sha.into(),
        manifest_sha256: digest(&serde_json::to_vec(artifact).expect("manifest is serializable")),
        changed_files,
        original_digests,
        review_artifacts,
    })
}

/// Validate a bounded raw image from a private capture, not a producer
/// manifest. The caller must verify its capture binding before using it.
pub fn validate_captured_review_image(
    repository: &str,
    name: &str,
    media_type: &str,
    bytes: &[u8],
    policy: &ArtifactPolicy,
    guard: &impl ArtifactGuard,
) -> Result<(), ArtifactError> {
    validate_path(name)?;
    if !guard.allows_repository(repository) || !guard.allows_review_artifact(repository, name) {
        return Err(ArtifactError::PolicyDenied);
    }
    if policy.max_review_artifacts == 0
        || bytes.len() > policy.max_binary_bytes
        || bytes.len() > policy.max_total_bytes
    {
        return Err(ArtifactError::SizeExceeded);
    }
    scan_review_image(
        &ValidatedReviewArtifact {
            name: name.into(),
            media_type: media_type.into(),
            sha256: digest(bytes),
            bytes: bytes.to_vec(),
        },
        guard,
    )
}

fn scan_review_image(
    image: &ValidatedReviewArtifact,
    guard: &impl ArtifactGuard,
) -> Result<(), ArtifactError> {
    guard.scan_bytes(image.name.as_bytes())?;
    guard.scan_bytes(&image.bytes)?;
    if !matches_image_signature(image) {
        return Err(ArtifactError::BinaryRejected);
    }
    guard.validate_and_scan_image(image)
}

fn matches_image_signature(image: &ValidatedReviewArtifact) -> bool {
    match image.media_type.as_str() {
        "image/png" => image.bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/webp" => image.bytes.starts_with(b"RIFF") && image.bytes.get(8..12) == Some(b"WEBP"),
        _ => false,
    }
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn has_descendant(entries: &BTreeMap<String, InspectedEntry>, path: &str) -> bool {
    let prefix = format!("{path}/");
    entries
        .range(prefix.clone()..)
        .next()
        .is_some_and(|(key, _)| key.starts_with(&prefix))
}

fn bounded_text(text: &str, limit: usize) -> Result<(), ArtifactError> {
    if text.len() > limit {
        return Err(ArtifactError::SizeExceeded);
    }
    if text.contains('\0') {
        return Err(ArtifactError::MalformedPatch);
    }
    Ok(())
}

fn apply_edits(
    original: &str,
    edits: &[ByteEdit],
    policy: &ArtifactPolicy,
    guard: &impl ArtifactGuard,
    input_bytes: &mut usize,
) -> Result<String, ArtifactError> {
    if edits.is_empty() {
        return Err(ArtifactError::MalformedPatch);
    }
    if edits.len() > policy.max_edits_per_file {
        return Err(ArtifactError::TooManyArtifacts);
    }
    let mut previous_start = None;
    let mut cursor = 0;
    let mut size = 0;
    for edit in edits {
        let observed = original
            .get(edit.start..edit.end)
            .ok_or(ArtifactError::MalformedPatch)?;
        if edit.start < cursor || previous_start.is_some_and(|start| edit.start <= start) {
            return Err(ArtifactError::OverlappingEdit);
        }
        bounded_text(&edit.expected, policy.max_text_bytes)?;
        bounded_text(&edit.replacement, policy.max_text_bytes)?;
        add_size(input_bytes, edit.expected.len(), policy.max_total_bytes)?;
        add_size(input_bytes, edit.replacement.len(), policy.max_total_bytes)?;
        if observed != edit.expected {
            return Err(ArtifactError::SourceMismatch);
        }
        add_size(&mut size, edit.start - cursor, policy.max_text_bytes)?;
        add_size(&mut size, edit.replacement.len(), policy.max_text_bytes)?;
        guard.scan_bytes(edit.expected.as_bytes())?;
        guard.scan_bytes(edit.replacement.as_bytes())?;
        previous_start = Some(edit.start);
        cursor = edit.end;
    }
    add_size(&mut size, original.len() - cursor, policy.max_text_bytes)?;
    let mut result = String::with_capacity(size);
    cursor = 0;
    for edit in edits {
        result.push_str(&original[cursor..edit.start]);
        result.push_str(&edit.replacement);
        cursor = edit.end;
    }
    result.push_str(&original[cursor..]);
    Ok(result)
}

fn validate_envelope(
    artifact: &ImplementationArtifact,
    base: &InspectedArtifactBase<'_>,
    policy: &ArtifactPolicy,
    guard: &impl ArtifactGuard,
) -> Result<(), ArtifactError> {
    if artifact.api_version != IMPLEMENTATION_ARTIFACT_VERSION {
        return Err(ArtifactError::UnsupportedVersion);
    }
    validate_repository(&artifact.repository)?;
    validate_sha(&artifact.base_sha)?;
    validate_sha(base.inspected_sha)?;
    validate_sha(base.live_sha)?;
    if !artifact.repository.eq_ignore_ascii_case(base.repository)
        || !guard.allows_repository(base.repository)
    {
        return Err(ArtifactError::PolicyDenied);
    }
    if !artifact.base_sha.eq_ignore_ascii_case(base.inspected_sha)
        || !base.live_sha.eq_ignore_ascii_case(base.inspected_sha)
    {
        return Err(ArtifactError::BaseDrift);
    }
    if artifact.changes.is_empty() {
        return Err(ArtifactError::EmptyChanges);
    }
    if artifact.changes.len() > policy.max_changes
        || artifact.review_artifacts.len() > policy.max_review_artifacts
    {
        return Err(ArtifactError::TooManyArtifacts);
    }
    Ok(())
}

fn validate_repository(repository: &str) -> Result<(), ArtifactError> {
    let parts = repository.split('/').collect::<Vec<_>>();
    if parts.len() != 2
        || parts
            .iter()
            .any(|part| part.is_empty() || *part == "." || *part == "..")
        || repository.bytes().any(|byte| {
            !(byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_' | b'/'))
        })
    {
        return Err(ArtifactError::InvalidRepository);
    }
    Ok(())
}

fn validate_sha(value: &str) -> Result<(), ArtifactError> {
    if value.len() != 40 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(ArtifactError::InvalidBaseSha);
    }
    Ok(())
}

fn validate_path(path: &str) -> Result<(), ArtifactError> {
    if path.is_empty()
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains(['\\', ':'])
        || path.len() > 1024
        || path
            .bytes()
            .any(|byte| byte == 0 || byte.is_ascii_control())
        || path.split('/').any(|part| {
            part.is_empty()
                || part == "."
                || part == ".."
                || part.eq_ignore_ascii_case(".git")
                || part.ends_with(['.', ' '])
        })
    {
        return Err(ArtifactError::InvalidPath);
    }
    Ok(())
}

fn add_size(total: &mut usize, size: usize, limit: usize) -> Result<(), ArtifactError> {
    *total = total.checked_add(size).ok_or(ArtifactError::SizeExceeded)?;
    if *total > limit {
        return Err(ArtifactError::SizeExceeded);
    }
    Ok(())
}

fn parse_digest(value: &str) -> Result<[u8; 32], ArtifactError> {
    if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(ArtifactError::DigestMismatch);
    }
    let mut digest = [0u8; 32];
    for (index, byte) in digest.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16)
            .map_err(|_| ArtifactError::DigestMismatch)?;
    }
    Ok(digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const DRIFT: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const REPO: &str = "example/project";

    struct Guard {
        evidence: bool,
        image_result: Result<(), ArtifactError>,
    }

    const GUARD: Guard = Guard {
        evidence: false,
        image_result: Err(ArtifactError::ScannerUnavailable),
    };

    impl ArtifactGuard for Guard {
        fn allows_repository(&self, repository: &str) -> bool {
            repository == REPO
        }
        fn allows_text_path(&self, _: &str, path: &str) -> bool {
            !path.starts_with(".github/")
        }
        fn allows_review_artifact(&self, _: &str, _: &str) -> bool {
            self.evidence
        }
        fn scan_bytes(&self, bytes: &[u8]) -> Result<(), ArtifactError> {
            let fixture = b"test-only-secret";
            if bytes.windows(fixture.len()).any(|window| window == fixture) {
                return Err(ArtifactError::SecretDetected);
            }
            Ok(())
        }
        fn validate_and_scan_image(
            &self,
            _: &ValidatedReviewArtifact,
        ) -> Result<(), ArtifactError> {
            self.image_result.clone()
        }
    }

    fn base(entries: &BTreeMap<String, InspectedEntry>) -> InspectedArtifactBase<'_> {
        InspectedArtifactBase {
            repository: REPO,
            inspected_sha: BASE,
            live_sha: BASE,
            entries,
        }
    }

    fn manifest(changes: Vec<TextChange>) -> ImplementationArtifact {
        ImplementationArtifact {
            api_version: IMPLEMENTATION_ARTIFACT_VERSION.into(),
            repository: REPO.into(),
            base_sha: BASE.into(),
            changes,
            review_artifacts: Vec::new(),
        }
    }

    fn add(path: &str, content: &str) -> TextChange {
        TextChange::Add {
            path: path.into(),
            content: content.into(),
        }
    }

    fn edit(start: usize, end: usize, expected: &str, replacement: &str) -> ByteEdit {
        ByteEdit {
            start,
            end,
            expected: expected.into(),
            replacement: replacement.into(),
        }
    }

    fn patch(path: &str, original: &str, edits: Vec<ByteEdit>) -> TextChange {
        TextChange::Patch {
            path: path.into(),
            original_sha256: format!("{:x}", Sha256::digest(original)),
            edits,
        }
    }

    fn prepare(
        input: &ImplementationArtifact,
        entries: &BTreeMap<String, InspectedEntry>,
    ) -> Result<PreparedImplementationArtifact, ArtifactError> {
        prepare_implementation_artifact(input, &base(entries), &ArtifactPolicy::default(), &GUARD)
    }

    #[test]
    fn mixed_round_trip_preserves_untouched_bytes() {
        let rust = "old\r\nkeep\r\n終";
        let entries = BTreeMap::from([
            ("lib.rs".into(), InspectedEntry::Text(rust.into())),
            ("ui.ts".into(), InspectedEntry::Text("old".into())),
            ("ui.css".into(), InspectedEntry::Text("old\n".into())),
            ("untouched".into(), InspectedEntry::Unsupported),
        ]);
        let input = manifest(vec![
            patch("lib.rs", rust, vec![edit(0, 3, "old", "new")]),
            patch("ui.ts", "old", vec![edit(0, 3, "old", "new")]),
            patch("ui.css", "old\n", vec![edit(0, 3, "old", "new")]),
            add("docs/review.md", "added"),
        ]);
        let serialized = serde_json::to_value(&input).unwrap();
        assert_eq!(serialized["changes"][0]["kind"], "patch");
        assert!(serialized["changes"][0]["originalSha256"].is_string());
        let wire = serde_json::to_vec(&serialized).unwrap();
        let decoded = ImplementationArtifact::from_json(&wire, wire.len()).unwrap();
        assert!(decoded == input);
        let result = prepare(&decoded, &entries).unwrap();
        assert_eq!(
            result.changed_files,
            BTreeMap::from([
                ("lib.rs".into(), "new\r\nkeep\r\n終".into()),
                ("ui.ts".into(), "new".into()),
                ("ui.css".into(), "new\n".into()),
                ("docs/review.md".into(), "added".into()),
            ])
        );
        assert!(result == prepare(&input, &entries).unwrap());
    }

    #[test]
    fn wire_decoder_rejects_oversize_unknown_versions_and_malformed_json_without_payloads() {
        let mut input = manifest(vec![add("file", "fixture-private-value")]);
        input.api_version = "fixture-private-version".into();
        let wire = serde_json::to_vec(&input).unwrap();
        assert_eq!(
            ImplementationArtifact::from_json(&wire, wire.len() - 1).err(),
            Some(ArtifactError::SizeExceeded)
        );
        assert_eq!(
            ImplementationArtifact::from_json(&wire, wire.len()).err(),
            Some(ArtifactError::UnsupportedVersion)
        );
        let invalid = br#"{"apiVersion":"autofactum.dev/implementation-artifact/v1alpha1","fixture-private-field":1}"#;
        let error = ImplementationArtifact::from_json(invalid, invalid.len())
            .err()
            .unwrap();
        assert_eq!(error.code(), "malformed_manifest");
        assert!(!format!("{error:?} {error}").contains("fixture-private"));
    }

    #[test]
    fn legacy_replacement_keeps_full_contents() {
        let entries = BTreeMap::from([("file".into(), InspectedEntry::Text("before".into()))]);
        let wire = serde_json::json!({
            "path": "file", "changeType": "modified", "content": "after\r\n"
        });
        let replacement: LegacyTextChange = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(&replacement).unwrap(), wire);
        let prepared = prepare(
            &ImplementationArtifact::from_legacy(&base(&entries), vec![replacement]),
            &entries,
        )
        .unwrap();
        assert_eq!(prepared.changed_files["file"], "after\r\n");
        assert_eq!(prepared.base_sha, BASE);
    }

    #[test]
    fn drift_precedes_processing_and_foreign_repository_is_denied() {
        let mut input = manifest(vec![add("../malformed", "")]);
        let entries = BTreeMap::new();
        let mut inspected = base(&entries);
        inspected.live_sha = DRIFT;
        assert_eq!(
            prepare_implementation_artifact(&input, &inspected, &ArtifactPolicy::default(), &GUARD)
                .err(),
            Some(ArtifactError::BaseDrift)
        );
        input.repository = "foreign/project".into();
        assert_eq!(
            prepare(&input, &entries).err(),
            Some(ArtifactError::PolicyDenied)
        );
    }

    #[test]
    fn invalid_and_overlapping_ranges_fail_closed() {
        let entries = BTreeMap::from([("file".into(), InspectedEntry::Text("éabc".into()))]);
        for (edits, reason) in [
            (vec![edit(1, 2, "", "x")], ArtifactError::MalformedPatch),
            (vec![edit(2, 9, "", "x")], ArtifactError::MalformedPatch),
            (vec![edit(2, 3, "b", "x")], ArtifactError::SourceMismatch),
            (
                vec![edit(2, 4, "ab", "x"), edit(3, 4, "b", "y")],
                ArtifactError::OverlappingEdit,
            ),
            (
                vec![edit(2, 2, "", "x"), edit(2, 2, "", "y")],
                ArtifactError::OverlappingEdit,
            ),
        ] {
            let input = manifest(vec![add("first", "safe"), patch("file", "éabc", edits)]);
            assert_eq!(prepare(&input, &entries).err(), Some(reason));
        }
        let input = manifest(vec![patch("file", "other", vec![edit(0, 0, "", "x")])]);
        assert_eq!(
            prepare(&input, &entries).err(),
            Some(ArtifactError::SourceMismatch)
        );
    }

    #[test]
    fn rejects_unsafe_paths_and_conflicts() {
        let entries = BTreeMap::from([
            ("link".into(), InspectedEntry::Unsupported),
            ("directory/file".into(), InspectedEntry::Unsupported),
        ]);
        for path in [
            "../file",
            "/file",
            "C:/file",
            "foo//file",
            ".GiT/config",
            "link",
            "link/child",
            "directory",
        ] {
            assert_eq!(
                prepare(&manifest(vec![add(path, "")]), &entries).err(),
                Some(ArtifactError::InvalidPath)
            );
        }
        for (changes, reason) in [
            (
                vec![add("a", ""), add("a", "")],
                ArtifactError::DuplicatePath,
            ),
            (
                vec![add("a", ""), add("a/child", "")],
                ArtifactError::InvalidPath,
            ),
            (
                vec![add(".github/workflow", "")],
                ArtifactError::PolicyDenied,
            ),
        ] {
            assert_eq!(prepare(&manifest(changes), &entries).err(), Some(reason));
        }
    }

    #[test]
    fn rejects_secret_in_reconstructed_content_and_aggregate_size() {
        let entries = BTreeMap::from([("file".into(), InspectedEntry::Text("test-only-".into()))]);
        let input = manifest(vec![patch(
            "file",
            "test-only-",
            vec![edit(10, 10, "", "secret")],
        )]);
        assert_eq!(
            prepare(&input, &entries).err(),
            Some(ArtifactError::SecretDetected)
        );
        let policy = ArtifactPolicy {
            max_total_bytes: 5,
            ..ArtifactPolicy::default()
        };
        let input = manifest(vec![add("a", "one"), add("b", "two")]);
        assert_eq!(
            prepare_implementation_artifact(&input, &base(&entries), &policy, &GUARD).err(),
            Some(ArtifactError::SizeExceeded)
        );
    }

    #[test]
    fn validated_evidence_is_separate_and_size_bounded() {
        // The guard here is a fixture for the handoff, not an image decoder.
        let encoded = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+j9uoAAAAASUVORK5CYII=";
        let bytes = STANDARD.decode(encoded).unwrap();
        let mut input = manifest(vec![add("file", "ok")]);
        input.review_artifacts.push(ReviewArtifact {
            name: "images/review.png".into(),
            media_type: "image/png".into(),
            size_bytes: bytes.len(),
            sha256: format!("{:x}", Sha256::digest(&bytes)),
            content_base64: encoded.into(),
        });
        let entries = BTreeMap::new();
        let inspected = base(&entries);
        let guard = Guard {
            evidence: true,
            image_result: Ok(()),
        };
        let mut policy = ArtifactPolicy::default();
        let result = prepare_implementation_artifact(&input, &inspected, &policy, &guard).unwrap();
        assert!(!result.changed_files().contains_key("images/review.png"));
        assert_eq!(result.review_artifacts()[0].bytes(), bytes);
        policy.max_binary_bytes = bytes.len() - 1;
        assert_eq!(
            prepare_implementation_artifact(&input, &inspected, &policy, &guard).err(),
            Some(ArtifactError::SizeExceeded)
        );
    }

    #[test]
    fn evidence_requires_authentic_digest_and_authorized_validator() {
        let entries = BTreeMap::new();
        let inspected = base(&entries);
        let policy = ArtifactPolicy::default();
        let mut input = manifest(vec![add("file", "ok")]);
        let bytes = b"\x89PNG\r\n\x1a\n";
        input.review_artifacts.push(ReviewArtifact {
            name: "review.png".into(),
            media_type: "image/png".into(),
            size_bytes: bytes.len(),
            sha256: format!("{:x}", Sha256::digest(bytes)),
            content_base64: STANDARD.encode(bytes),
        });
        assert_eq!(
            prepare(&input, &entries).err(),
            Some(ArtifactError::PolicyDenied)
        );
        let guard = Guard {
            evidence: true,
            ..GUARD
        };
        let run = |input: &ImplementationArtifact| {
            prepare_implementation_artifact(input, &inspected, &policy, &guard).err()
        };
        assert_eq!(run(&input), Some(ArtifactError::ScannerUnavailable));
        input.review_artifacts[0].media_type = "image/webp".into();
        assert_eq!(run(&input), Some(ArtifactError::BinaryRejected));
        input.review_artifacts[0].media_type = "image/png".into();
        let invalid = Guard {
            evidence: true,
            image_result: Err(ArtifactError::BinaryRejected),
        };
        assert_eq!(
            prepare_implementation_artifact(&input, &inspected, &policy, &invalid).err(),
            Some(ArtifactError::BinaryRejected)
        );
        input.review_artifacts[0].sha256 = "é".repeat(32);
        assert_eq!(run(&input), Some(ArtifactError::DigestMismatch));
        let secret = b"test-only-secret";
        input.review_artifacts[0].size_bytes = secret.len();
        input.review_artifacts[0].sha256 = format!("{:x}", Sha256::digest(secret));
        input.review_artifacts[0].content_base64 = STANDARD.encode(secret);
        assert_eq!(run(&input), Some(ArtifactError::SecretDetected));
    }
}
