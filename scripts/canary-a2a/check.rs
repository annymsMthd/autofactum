use std::{
    collections::BTreeMap,
    io::{Read, stdin},
    process::{Command, ExitCode},
};

use autofactum_workflow_schema::{
    ArtifactError, ArtifactGuard, ArtifactPolicy, ImplementationArtifact, InspectedArtifactBase,
    InspectedEntry, TextChange, prepare_implementation_artifact,
};

const REPOSITORY: &str = "annymsMthd/autofactum";
const BASE: &str = "fbf1af5163d060a6a3baffd9257e76f844ed38de";
const TARGET: &str = "frontend/index.html";
const OLD: &str = "Autofactum Factory Floor";
const NEW: &str = "Atelier de production d’Autofactum";
const LIMIT: usize = 24 * 1024 * 1024;

struct CanaryGuard<'a> {
    localized: &'a str,
}

impl ArtifactGuard for CanaryGuard<'_> {
    fn allows_repository(&self, repository: &str) -> bool {
        repository == REPOSITORY
    }

    fn allows_text_path(&self, repository: &str, path: &str) -> bool {
        self.allows_repository(repository) && path == TARGET
    }

    // Exact-content allowlist, not a general-purpose secret scanner.
    fn scan_bytes(&self, bytes: &[u8]) -> Result<(), ArtifactError> {
        [TARGET, OLD, NEW, self.localized]
            .iter()
            .any(|known| bytes == known.as_bytes())
            .then_some(())
            .ok_or(ArtifactError::PolicyDenied)
    }
}

fn git(args: &[&str]) -> Vec<u8> {
    let result = Command::new("git")
        .arg("--no-replace-objects")
        .args(args)
        .output()
        .expect("Git unavailable");
    assert!(result.status.success(), "Git inspection failed");
    result.stdout
}

fn original() -> String {
    String::from_utf8(git(&["cat-file", "blob", &format!("{BASE}:{TARGET}")]))
        .expect("Pinned target is not UTF-8")
}

fn inspect() -> (BTreeMap<String, InspectedEntry>, String) {
    assert_eq!(git(&["cat-file", "-t", BASE]), b"commit\n");
    let tree = git(&["ls-tree", "-r", "-z", BASE]);
    let mut entries = BTreeMap::new();
    let mut inspected = None;
    for record in tree
        .split(|&byte| byte == 0)
        .filter(|part| !part.is_empty())
    {
        let record = std::str::from_utf8(record).expect("Unsupported non-UTF-8 Git path");
        let (header, path) = record.split_once('\t').expect("Malformed tree record");
        let entry = if path == TARGET {
            assert!(
                header.starts_with("100644 blob "),
                "Target is not a regular file"
            );
            let original = original();
            inspected = Some(original.clone());
            InspectedEntry::Text(original)
        } else {
            // All other entries are outside the canary's one-file allowlist.
            InspectedEntry::Unsupported
        };
        assert!(
            entries.insert(path.to_owned(), entry).is_none(),
            "Duplicate Git path"
        );
    }
    (entries, inspected.expect("Pinned target missing"))
}

fn check() -> Result<(), String> {
    let mut body = Vec::new();
    stdin()
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut body)
        .map_err(|_| "cannot_read_input".to_owned())?;
    let artifact =
        ImplementationArtifact::from_json(&body, LIMIT).map_err(|error| error.code().to_owned())?;
    let (entries, original) = inspect();
    let base = InspectedArtifactBase {
        repository: REPOSITORY,
        inspected_sha: BASE,
        live_sha: BASE,
        entries: &entries,
    };
    if !artifact.review_artifacts.is_empty() {
        return Err("unexpected_review_evidence".to_owned());
    }
    let localized = original.replacen(OLD, NEW, 1);
    let prepared = prepare_implementation_artifact(
        &artifact,
        &base,
        &ArtifactPolicy::default(),
        &CanaryGuard {
            localized: &localized,
        },
    )
    .map_err(|error| error.code().to_owned())?;
    let [TextChange::Patch { path, edits, .. }] = artifact.changes.as_slice() else {
        return Err("expected_one_title_patch".to_owned());
    };
    let start = original.find(OLD).expect("Pinned title missing");
    assert_eq!(
        original.matches(OLD).count(),
        1,
        "Pinned title is ambiguous"
    );
    if path != TARGET
        || edits.len() != 1
        || edits[0].start != start
        || edits[0].end != start + OLD.len()
        || edits[0].expected != OLD
        || edits[0].replacement != NEW
        || prepared.changed_files().get(TARGET) != Some(&localized)
    {
        return Err("unexpected_behavior".to_owned());
    }
    Ok(())
}

fn main() -> ExitCode {
    match check() {
        Ok(()) => {
            println!("PASS: v1alpha1 exact localized title patch");
            ExitCode::SUCCESS
        }
        Err(code) => {
            eprintln!("FAIL: {code}");
            ExitCode::FAILURE
        }
    }
}
