use std::{fs, path::Path, process::Command};

fn startup_failure(flag: &str, state: Option<&Path>) -> String {
    let mut worker = Command::new(env!("CARGO_BIN_EXE_autofactum-worker"));
    worker.env_clear().env("AUTOFACUM_ISOLATED_PR_ONLY", flag);
    if let Some(state) = state {
        worker.env("AUTOFACUM_STATE_DIR", state);
    }
    // Deliberately no database, network, or actual credentials.
    let result = worker.output().unwrap();
    assert!(!result.status.success());
    assert!(result.stdout.is_empty());
    String::from_utf8(result.stderr).unwrap()
}

#[test]
fn isolated_pr_only_refuses_unsafe_startup_before_database_access() {
    assert!(startup_failure("yes", None).contains("AUTOFACUM_ISOLATED_PR_ONLY must be 0 or 1"));
    assert!(startup_failure("1", None).contains("requires explicit AUTOFACUM_STATE_DIR"));

    let state = tempfile::tempdir().unwrap();
    assert!(startup_failure("1", Some(state.path())).contains("DATABASE_URL must be configured"));
    let secrets = state.path().join("secrets");
    fs::create_dir(&secrets).unwrap();
    fs::write(secrets.join("github-merge-app.pem"), b"synthetic").unwrap();
    assert!(startup_failure("1", Some(state.path())).contains("refuses merge credential files"));
    assert!(startup_failure("0", Some(state.path())).contains("DATABASE_URL must be configured"));
}
