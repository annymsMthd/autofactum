//! Offline-only scheduler for a single operator-authorized Docker attempt.
//! No Docker client, production grant, or publication receipt.
use crate::artifact_staging::{CandidateReceipt, VerifiedCandidate};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};
use uuid::Uuid;

mod mixed;

pub(crate) fn rust_sql_validator_assets_sha256() -> String {
    let mut digest = Sha256::new();
    for asset in [
        include_bytes!("../../script-runner/src/rust-sql-handoff-v1.json").as_slice(),
        include_bytes!("../../../scripts/preflight-mixed-candidate.py").as_slice(),
        include_bytes!("../../../scripts/run-offline-candidate-docker.py").as_slice(),
        include_bytes!("../../../scripts/preflight-rust.py").as_slice(),
        include_bytes!("../../../scripts/preflight-sql.py").as_slice(),
        include_bytes!("../../../scripts/preflight-sql-suite.sh").as_slice(),
    ] {
        digest.update((asset.len() as u64).to_be_bytes());
        digest.update(asset);
    }
    format!("{:x}", digest.finalize())
}

const LIMIT: usize = 8192;
const BACKEND: &str = "docker-only-preflight-v1";
const COMMAND: &str = "41002893da97dcc9e3dafa7877908227e6eb06216d7bf1d80af9739a0f149bb0";
const BUILD_PROBE: &str = "63fa2aec547418f19f7c8f35816650cff746533f4818fac971dd1b7638547b52";
const BROWSER_PROBE: &str = "0a62affff77b23af8cc22464ad9d01ae7cba19f6c87571cfc1050671046f4b68";
const BROWSER_CAPTURE_PROBE: &str =
    "650bd57dbf4641dc1650e838603496f72da4e0fb0466babecbd5a01536b49f04";
pub(crate) const SCREENSHOT_NAME: &str = "review.png";
const SCREENSHOT_LIMIT: usize = 512 * 1024;
const BUILD_IMAGE: &str = "sha256:847f71bbb3f17fc1032d50d75bf6fb3fdcf188b16dff81f24667fe9ae9409e01";
const BROWSER_IMAGE: &str =
    "sha256:35524db2ea7f14c0c4a6a5639fb8b6996144e873b1b9ac0ccbba3577c382a40d";
const LOCK: &str = "dd61ac7ff10851abd0cbdc4729b277c1f3eac78072a6c89cf3a3f443793c60c9";

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OfflineDockerProfile {
    Build,
    #[serde(rename = "rust-sql-v1")]
    RustSql,
    Browser,
    #[serde(rename = "browser-evidence")]
    BrowserEvidence,
}

impl OfflineDockerProfile {
    fn pin(self) -> String {
        if self == Self::RustSql {
            return mixed::policy_sha256();
        }
        match self {
            Self::Build => "2812e8af9e9706bc236fe906e9032685792dd31558fac4b24582cbc7147e6c6b",
            Self::Browser => "0dcd8956e03e4207c20e697459ec203eeeeec02b28a222ff678a67a1ac0ecfa5",
            Self::BrowserEvidence => {
                "9b6e8548d78143f02a8fd06b454fe6a38e721eefec6950bfee0dd3f8b4f42859"
            }
            Self::RustSql => unreachable!(),
        }
        .into()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct OfflineDockerGrant {
    version: u32,
    grant_id: Uuid,
    blueprint_sha256: String,
    test_node: String,
    profile: Profile,
    candidate: CandidateReceipt,
    receipt_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    frontend_tree: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mixed_commit: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Profile {
    name: OfflineDockerProfile,
    version: u32,
    policy_sha256: String,
}

#[derive(Clone, Copy)]
pub struct OfflineDockerTask<'a> {
    pub grant_id: Uuid,
    pub blueprint_sha256: &'a str,
    pub test_node: &'a str,
    pub profile: OfflineDockerProfile,
}

impl OfflineDockerGrant {
    /// Describe the exact task for operator review. This does not install
    /// a grant. Only the operator may author grant.json in the private slot.
    pub fn describe(
        candidate: &VerifiedCandidate,
        task: OfflineDockerTask<'_>,
    ) -> Result<Self, DockerHandoffDenied> {
        if task.grant_id.is_nil()
            || !hex(task.blueprint_sha256, 64)
            || task.test_node.is_empty()
            || task.test_node.len() > 128
            || !task
                .test_node
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        {
            return Err(DockerHandoffDenied);
        }
        let receipt_sha256 = candidate
            .docker_preflight_receipt_sha256()
            .map_err(denied)?;
        let mixed = task.profile == OfflineDockerProfile::RustSql;
        Ok(Self {
            version: 1,
            grant_id: task.grant_id,
            blueprint_sha256: task.blueprint_sha256.into(),
            test_node: task.test_node.into(),
            profile: Profile {
                name: task.profile,
                version: 1,
                policy_sha256: task.profile.pin(),
            },
            candidate: candidate.receipt().clone(),
            mixed_commit: if mixed {
                Some(
                    candidate
                        .offline_mixed_commit(task.grant_id, &receipt_sha256)
                        .map_err(denied)?,
                )
            } else {
                None
            },
            receipt_sha256,
            frontend_tree: if mixed {
                None
            } else {
                Some(candidate.offline_frontend_tree().map_err(denied)?)
            },
        })
    }
}

#[derive(Debug, thiserror::Error)]
#[error("offline Docker handoff denied")]
pub struct DockerHandoffDenied;

fn denied<T>(_: T) -> DockerHandoffDenied {
    DockerHandoffDenied
}

#[derive(Debug, PartialEq, Eq)]
pub enum OfflineDockerState {
    AwaitingOperator,
    Claimed, // running or interrupted; never retry in this slot
    Failed,
    Passed,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Evidence {
    version: String,
    status: String,
    backend: String,
    candidate: CandidateReceipt,
    receipt_sha256: String,
    frontend_tree: String,
    profile: Profile,
    build: Build,
    browser: Option<Browser>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Build {
    image: String,
    probe_sha256: String,
    command_sha256: String,
    invocation_sha256: String,
    source_sha256: String,
    cache_sha256: String,
    lock_sha256: String,
    memory_peak: u64,
    pids_peak: u64,
    cpu_throttled: u64,
    seconds: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Browser {
    image: String,
    browser: String,
    probe_sha256: String,
    manifest_sha256: String,
    screenshot: Option<Screenshot>,
    memory_peak: u64,
    pids_peak: u64,
    seconds: f64,
}

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Screenshot {
    name: String,
    media_type: String,
    size_bytes: usize,
    sha256: String,
}

impl Screenshot {
    fn matches(&self, png: &[u8]) -> bool {
        self.name == SCREENSHOT_NAME
            && self.media_type == "image/png"
            && self.size_bytes == png.len()
            && self.sha256 == format!("{:x}", Sha256::digest(png))
            && png.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\x03\xc0\0\0\x02\x80")
    }
}

type ScanScreenshot<'a> = &'a dyn Fn(&[u8]) -> Result<(), DockerHandoffDenied>;

impl Evidence {
    fn matches(&self, grant: &OfflineDockerGrant) -> bool {
        let b = &self.build;
        self.version == "candidate-docker-preflight-v1"
            && self.status == "passed"
            && self.backend == BACKEND
            && self.candidate == grant.candidate
            && self.receipt_sha256 == grant.receipt_sha256
            && Some(&self.frontend_tree) == grant.frontend_tree.as_ref()
            && self.profile == grant.profile
            && b.image == BUILD_IMAGE
            && b.probe_sha256 == BUILD_PROBE
            && b.command_sha256 == COMMAND
            && b.lock_sha256 == LOCK
            && [&b.invocation_sha256, &b.source_sha256, &b.cache_sha256]
                .iter()
                .all(|v| hex(v, 64))
            && (1..=805_306_368).contains(&b.memory_peak)
            && (1..=96).contains(&b.pids_peak)
            && b.cpu_throttled <= u32::MAX.into()
            && (0.0..=155.0).contains(&b.seconds)
            && match (&self.browser, grant.profile.name) {
                (None, OfflineDockerProfile::Build) => true,
                (
                    Some(b),
                    profile @ (OfflineDockerProfile::Browser
                    | OfflineDockerProfile::BrowserEvidence),
                ) => {
                    let capture = profile == OfflineDockerProfile::BrowserEvidence;
                    b.image == BROWSER_IMAGE
                        && b.probe_sha256
                            == if capture {
                                BROWSER_CAPTURE_PROBE
                            } else {
                                BROWSER_PROBE
                            }
                        && b.screenshot.is_some() == capture
                        && hex(&b.manifest_sha256, 64)
                        && browser_version(&b.browser)
                        && (1..=1_073_741_824).contains(&b.memory_peak)
                        && (1..=192).contains(&b.pids_peak)
                        && (0.0..=72.0).contains(&b.seconds)
                }
                _ => false,
            }
    }
}

fn browser_version(value: &str) -> bool {
    let value = value.strip_prefix("Headless").unwrap_or(value);
    value.strip_prefix("Chrome/145.").is_some_and(|rest| {
        let parts: Vec<_> = rest.split('.').collect();
        parts.len() == 3
            && parts
                .iter()
                .all(|s| !s.is_empty() && s.len() <= 6 && s.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn hex(s: &str, width: usize) -> bool {
    s.len() == width
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase", tag = "status")]
enum ResultFile {
    Passed {
        request: OfflineDockerGrant,
        evidence: Box<PassedEvidence>,
    },
    Failed {
        request: OfflineDockerGrant,
    },
}

#[derive(Deserialize)]
#[serde(untagged)]
enum PassedEvidence {
    Mixed(mixed::Evidence),
    Frontend(Evidence),
}

impl PassedEvidence {
    fn verify(
        self,
        expected: &OfflineDockerGrant,
    ) -> Result<Option<Screenshot>, DockerHandoffDenied> {
        match self {
            Self::Mixed(evidence) if evidence.matches(expected) => Ok(None),
            Self::Frontend(evidence) if evidence.matches(expected) => {
                Ok(evidence.browser.and_then(|browser| browser.screenshot))
            }
            _ => Err(DockerHandoffDenied),
        }
    }
}

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Receipt {
    version: u32,
    request: OfflineDockerGrant,
    result_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    screenshot: Option<Screenshot>,
}

/// Local same-operator trust boundary. Use a canonical private directory on a
/// persistent local filesystem with atomic links and directory fsync. Trusted
/// parents and the spool must be inaccessible to producers/candidate jobs.
pub struct OfflineDockerScheduler {
    root: PathBuf,
    uid: u32,
}

impl OfflineDockerScheduler {
    pub fn open(root: &Path) -> Result<Self, DockerHandoffDenied> {
        let meta = fs::symlink_metadata(root).map_err(denied)?;
        if !meta.is_dir()
            || meta.permissions().mode() & 0o077 != 0
            || root.canonicalize().map_err(denied)? != root
        {
            return Err(DockerHandoffDenied);
        }
        Ok(Self {
            root: root.into(),
            uid: meta.uid(),
        })
    }

    /// Reserve or recover exactly one task. A private result is not accepted
    /// without the current grant, original request/claim and matching evidence.
    pub fn reconcile(
        &self,
        candidate: &VerifiedCandidate,
        task: OfflineDockerTask<'_>,
    ) -> Result<OfflineDockerState, DockerHandoffDenied> {
        self.reconcile_inner(candidate, task, false, None)
            .map(|(state, _)| state)
    }

    pub(crate) fn check_grant(
        &self,
        grant: &OfflineDockerGrant,
    ) -> Result<(), DockerHandoffDenied> {
        self.check("grant.json", grant)
    }

    pub(crate) fn reconcile_test(
        &self,
        candidate: &VerifiedCandidate,
        task: OfflineDockerTask<'_>,
        recovering: bool,
        scan: Option<ScanScreenshot<'_>>,
    ) -> Result<(OfflineDockerState, Option<serde_json::Value>), DockerHandoffDenied> {
        let (state, receipt) = self.reconcile_inner(candidate, task, recovering, scan)?;
        Ok((
            state,
            receipt
                .map(serde_json::to_value)
                .transpose()
                .map_err(denied)?,
        ))
    }

    fn reconcile_inner(
        &self,
        candidate: &VerifiedCandidate,
        task: OfflineDockerTask<'_>,
        recovering: bool,
        scan: Option<ScanScreenshot<'_>>,
    ) -> Result<(OfflineDockerState, Option<Receipt>), DockerHandoffDenied> {
        if scan.is_some() != (task.profile == OfflineDockerProfile::BrowserEvidence)
            || (scan.is_some() && self.root.ancestors().any(|dir| {
                !matches!(fs::symlink_metadata(dir.join(".git")), Err(error) if error.kind() == ErrorKind::NotFound)
                    || (dir.join("HEAD").is_file() && dir.join("objects").is_dir())
            }))
        {
            return Err(DockerHandoffDenied);
        }
        let slot = Self::open(&self.root)?;
        if slot.uid != self.uid {
            return Err(DockerHandoffDenied);
        }
        let expected = OfflineDockerGrant::describe(candidate, task)?;
        self.check("grant.json", &expected)?;
        if self.read("request.json")?.is_none() {
            // Never backfill an absent request from later files.
            if recovering {
                return Err(DockerHandoffDenied);
            }
            for file in [
                "claimed.json",
                "result.json",
                "receipt.json",
                SCREENSHOT_NAME,
            ] {
                if self.read_bounded(file, SCREENSHOT_LIMIT)?.is_some() {
                    return Err(DockerHandoffDenied);
                }
            }
            self.install("request.json", &expected)?;
        }
        self.check("request.json", &expected)?;
        let durable: Option<Receipt> = self.read("receipt.json")?.map(decode).transpose()?;
        if recovering && durable.is_none() {
            return Err(DockerHandoffDenied);
        }
        let result = self.read("result.json")?;
        let claimed: Option<OfflineDockerGrant> =
            self.read("claimed.json")?.map(decode).transpose()?;
        if claimed.as_ref().is_some_and(|claim| claim != &expected) {
            return Err(DockerHandoffDenied);
        }
        self.check("grant.json", &expected)?;
        let Some(raw) = result else {
            if durable.is_some() {
                return Err(DockerHandoffDenied);
            }
            return Ok((
                if claimed.is_some() {
                    OfflineDockerState::Claimed
                } else {
                    OfflineDockerState::AwaitingOperator
                },
                None,
            ));
        };
        if claimed.is_none() {
            return Err(DockerHandoffDenied);
        }
        match serde_json::from_slice(&raw).map_err(denied)? {
            ResultFile::Failed { request } if request == expected && durable.is_none() => {
                Ok((OfflineDockerState::Failed, None))
            }
            ResultFile::Passed { request, evidence } if request == expected => {
                let screenshot = evidence.verify(&expected)?;
                if let Some(scan) = scan {
                    let png = self
                        .read_bounded(SCREENSHOT_NAME, SCREENSHOT_LIMIT)?
                        .ok_or(DockerHandoffDenied)?;
                    if !screenshot.as_ref().is_some_and(|s| s.matches(&png)) {
                        return Err(DockerHandoffDenied);
                    }
                    scan(&png)?;
                    self.check("grant.json", &expected)?;
                }
                let receipt = Receipt {
                    version: 1,
                    request,
                    result_sha256: format!("{:x}", Sha256::digest(raw)),
                    screenshot,
                };
                if durable.is_none() {
                    self.install("receipt.json", &receipt)?;
                }
                let stored: Receipt =
                    decode(self.read("receipt.json")?.ok_or(DockerHandoffDenied)?)?;
                self.check("grant.json", &expected)?;
                if receipt != stored {
                    return Err(DockerHandoffDenied);
                }
                Ok((OfflineDockerState::Passed, Some(receipt)))
            }
            _ => Err(DockerHandoffDenied),
        }
    }

    fn check(&self, name: &str, expected: &OfflineDockerGrant) -> Result<(), DockerHandoffDenied> {
        let actual: OfflineDockerGrant = decode(self.read(name)?.ok_or(DockerHandoffDenied)?)?;
        if &actual != expected {
            return Err(DockerHandoffDenied);
        }
        Ok(())
    }

    pub(crate) fn read_screenshot(&self) -> Result<Vec<u8>, DockerHandoffDenied> {
        self.read_bounded(SCREENSHOT_NAME, SCREENSHOT_LIMIT)?
            .ok_or(DockerHandoffDenied)
    }

    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, DockerHandoffDenied> {
        self.read_bounded(name, LIMIT)
    }

    fn read_bounded(
        &self,
        name: &str,
        limit: usize,
    ) -> Result<Option<Vec<u8>>, DockerHandoffDenied> {
        let path = self.root.join(name);
        let before = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(DockerHandoffDenied),
        };
        let private = |m: &fs::Metadata| {
            m.is_file()
                && m.uid() == self.uid
                && m.mode() & 0o077 == 0
                && m.nlink() == 1
                && (1..=limit as u64).contains(&m.len())
        };
        if !private(&before) {
            return Err(DockerHandoffDenied);
        }
        let file = File::open(path).map_err(denied)?;
        let after = file.metadata().map_err(denied)?;
        if !private(&after) || before.ino() != after.ino() || before.dev() != after.dev() {
            return Err(DockerHandoffDenied);
        }
        let mut body = Vec::new();
        file.take((limit + 1) as u64)
            .read_to_end(&mut body)
            .map_err(denied)?;
        if body.len() as u64 != after.len() {
            return Err(DockerHandoffDenied);
        }
        Ok(Some(body))
    }

    fn install(&self, name: &str, value: &impl Serialize) -> Result<(), DockerHandoffDenied> {
        let bytes = serde_json::to_vec(value).map_err(denied)?;
        if bytes.len() > LIMIT {
            return Err(DockerHandoffDenied);
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&self.root).map_err(denied)?;
        tmp.write_all(&bytes).map_err(denied)?;
        tmp.as_file().sync_all().map_err(denied)?;
        match tmp.persist_noclobber(self.root.join(name)) {
            Ok(_) => (),
            Err(e) if e.error.kind() == ErrorKind::AlreadyExists => (),
            Err(_) => return Err(DockerHandoffDenied),
        }
        File::open(&self.root)
            .and_then(|dir| dir.sync_all())
            .map_err(denied)
    }
}

fn decode<T: DeserializeOwned>(raw: Vec<u8>) -> Result<T, DockerHandoffDenied> {
    serde_json::from_slice(&raw).map_err(denied)
}

#[cfg(test)]
pub(crate) fn fixture_passed_result(grant: &OfflineDockerGrant) -> serde_json::Value {
    use serde_json::json;
    let evidence = json!({
        "version": "candidate-docker-preflight-v1", "status": "passed", "backend": BACKEND,
        "candidate": grant.candidate, "receiptSha256": grant.receipt_sha256,
        "frontendTree": grant.frontend_tree, "profile": grant.profile,
        "build": { "image": BUILD_IMAGE, "probeSha256": BUILD_PROBE, "commandSha256": COMMAND,
            "invocationSha256": "a".repeat(64), "sourceSha256": "b".repeat(64),
            "cacheSha256": "c".repeat(64), "lockSha256": LOCK, "memoryPeak": 1,
            "pidsPeak": 1, "cpuThrottled": 0, "seconds": 1.0 }
    });
    json!({"status": "passed", "request": grant, "evidence": evidence})
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::os::unix::fs::DirBuilderExt;

    fn record(slot: &OfflineDockerScheduler, name: &str, value: &impl Serialize) {
        slot.install(name, value).unwrap();
    }

    #[test]
    fn offline_scheduler_denies_forgery_and_revalidates_after_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let candidate = crate::artifact_staging::tests::verified_frontend_fixture(tmp.path());
        let task = OfflineDockerTask {
            grant_id: Uuid::now_v7(),
            blueprint_sha256: &"a".repeat(64),
            test_node: "offline-test",
            profile: OfflineDockerProfile::Build,
        };
        let path = tmp.path().join("slot");
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let slot = OfflineDockerScheduler::open(&path).unwrap();
        let grant = OfflineDockerGrant::describe(&candidate, task).unwrap();
        let reconcile = || slot.reconcile(&candidate, task);
        assert!(reconcile().is_err());
        assert!(!slot.root.join("request.json").exists());
        record(&slot, "grant.json", &grant);
        for changed in [
            OfflineDockerTask {
                profile: OfflineDockerProfile::Browser,
                ..task
            },
            OfflineDockerTask {
                grant_id: Uuid::now_v7(),
                ..task
            },
            OfflineDockerTask {
                test_node: "other",
                ..task
            },
            OfflineDockerTask {
                blueprint_sha256: &"b".repeat(64),
                ..task
            },
        ] {
            assert!(slot.reconcile(&candidate, changed).is_err());
        }
        assert_eq!(reconcile().unwrap(), OfflineDockerState::AwaitingOperator);
        let result = fixture_passed_result(&grant);
        record(&slot, "result.json", &result);
        assert!(reconcile().is_err()); // result without a claim
        let remove = |name: &str| fs::remove_file(slot.root.join(name)).unwrap();
        remove("result.json");
        record(&slot, "claimed.json", &grant);
        assert_eq!(reconcile().unwrap(), OfflineDockerState::Claimed);
        let restart = || {
            OfflineDockerScheduler::open(&slot.root)
                .unwrap()
                .reconcile(&candidate, task)
        };
        assert_eq!(restart().unwrap(), OfflineDockerState::Claimed);
        record(
            &slot,
            "result.json",
            &json!({"status": "failed", "request": grant}),
        );
        assert_eq!(restart().unwrap(), OfflineDockerState::Failed);
        assert!(!slot.root.join("receipt.json").exists());
        remove("result.json");

        for (path, replacement) in [
            ("/request/grantId", json!(Uuid::now_v7())),
            ("/evidence/candidate/tree_sha", json!("0".repeat(40))),
            ("/evidence/receiptSha256", json!("0".repeat(64))),
            ("/evidence/profile/policySha256", json!("0".repeat(64))),
            ("/evidence/backend", json!("native")),
            ("/evidence/build/commandSha256", json!("0".repeat(64))),
            ("/evidence/build/image", json!("mutable-tag")),
            ("/evidence/build/pidsPeak", json!(97)),
        ] {
            let mut wrong = result.clone();
            *wrong.pointer_mut(path).unwrap() = replacement;
            record(&slot, "result.json", &wrong);
            assert!(restart().is_err(), "{path}");
            assert!(!slot.root.join("receipt.json").exists());
            remove("result.json");
        }
        record(&slot, "result.json", &result);
        assert_eq!(restart().unwrap(), OfflineDockerState::Passed); // import after lost acknowledgement
        assert_eq!(restart().unwrap(), OfflineDockerState::Passed);
        let grant_path = slot.root.join("grant.json");
        remove("grant.json");
        assert!(restart().is_err());
        record(&slot, "grant.json", &grant);
        fs::set_permissions(&grant_path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(restart().is_err());
        fs::set_permissions(&grant_path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut altered: Value = result.clone();
        altered["evidence"]["build"]["seconds"] = json!(2.0);
        remove("result.json");
        record(&slot, "result.json", &altered);
        assert!(restart().is_err()); // valid-shaped, different result bytes
        remove("result.json");
        record(&slot, "result.json", &result);
        let receipt_path = candidate.git_dir().parent().unwrap().join("receipt.json");
        let original = fs::read(&receipt_path).unwrap();
        fs::write(&receipt_path, b"{}").unwrap();
        assert!(restart().is_err()); // fresh staging verification on recovery
        fs::write(&receipt_path, original).unwrap();
        assert_eq!(restart().unwrap(), OfflineDockerState::Passed);
        remove("result.json");
        assert!(restart().is_err()); // receipt without provenance
    }
}
