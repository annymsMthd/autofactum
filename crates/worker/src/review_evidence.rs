//! Local-only evidence preflight. Does not store evidence or grant access to a Run.
mod image;
mod ocr;

use autofactum_workflow_schema::{ArtifactError, ArtifactGuard, ValidatedReviewArtifact};
use regex::bytes::{RegexSet, RegexSetBuilder};

pub use ocr::Tesseract;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanFailure {
    SecretDetected,
    Unavailable,
}

impl From<ScanFailure> for ArtifactError {
    fn from(error: ScanFailure) -> Self {
        match error {
            ScanFailure::SecretDetected => Self::SecretDetected,
            ScanFailure::Unavailable => Self::ScannerUnavailable,
        }
    }
}

/// Trusted repository secret policy. Check raw binary and text, not UTF-8 only.
pub trait SecretScanner {
    fn scan(&self, bytes: &[u8]) -> Result<(), ScanFailure>;
}

/// Local byte-pattern scanner. Rules are supplied by the operator, never by the
/// manifest. There is no empty or permissive default rule set.
pub struct SecretRules(RegexSet);

impl SecretRules {
    pub fn compile(rules: &[&str]) -> Result<Self, ScanFailure> {
        if rules.is_empty() || rules.len() > 256 || rules.iter().any(|rule| rule.len() > 4096) {
            return Err(ScanFailure::Unavailable);
        }
        let rules = RegexSetBuilder::new(rules)
            .unicode(false)
            .size_limit(8 * 1024 * 1024)
            .build()
            .map_err(|_| ScanFailure::Unavailable)?;
        if rules.is_match(b"") {
            return Err(ScanFailure::Unavailable);
        }
        Ok(Self(rules))
    }
}

impl SecretScanner for SecretRules {
    fn scan(&self, bytes: &[u8]) -> Result<(), ScanFailure> {
        if self.0.is_match(bytes) {
            Err(ScanFailure::SecretDetected)
        } else {
            Ok(())
        }
    }
}

/// OCR receives a normalized RGB raster in PPM format. Missing or uncertain
/// OCR results must be reported as unavailable. Never log pixels or text.
pub trait VisibleTextReader {
    fn read_text(&self, ppm: std::fs::File) -> Result<Vec<u8>, ScanFailure>;
}

pub struct ReviewEvidenceGuard<'a, P, S, O> {
    policy: &'a P,
    scanner: &'a S,
    ocr: &'a O,
}

impl<'a, P, S, O> ReviewEvidenceGuard<'a, P, S, O> {
    pub fn new(policy: &'a P, scanner: &'a S, ocr: &'a O) -> Self {
        Self {
            policy,
            scanner,
            ocr,
        }
    }
}

impl<P: ArtifactGuard, S: SecretScanner, O: VisibleTextReader> ArtifactGuard
    for ReviewEvidenceGuard<'_, P, S, O>
{
    fn allows_repository(&self, repository: &str) -> bool {
        self.policy.allows_repository(repository)
    }

    fn allows_text_path(&self, repository: &str, path: &str) -> bool {
        self.policy.allows_text_path(repository, path)
    }

    fn allows_review_artifact(&self, repository: &str, name: &str) -> bool {
        self.policy.allows_review_artifact(repository, name)
    }

    fn scan_bytes(&self, bytes: &[u8]) -> Result<(), ArtifactError> {
        self.policy.scan_bytes(bytes)?;
        self.scanner.scan(bytes).map_err(Into::into)
    }

    fn validate_and_scan_image(
        &self,
        evidence: &ValidatedReviewArtifact,
    ) -> Result<(), ArtifactError> {
        let raster = image::decode(evidence.media_type(), evidence.bytes(), |metadata| {
            self.scan_bytes(metadata)
        })?;
        for background in [255, 0] {
            if background == 0 && !raster.has_transparency() {
                break;
            }
            let ppm = raster.to_ppm(background)?;
            let text = self.ocr.read_text(ppm)?;
            if text.len() > ocr::MAX_TEXT_BYTES || std::str::from_utf8(&text).is_err() {
                return Err(ArtifactError::ScannerUnavailable);
            }
            self.scan_bytes(&text)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
