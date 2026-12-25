use std::{fs, path::Path, process::Command};

use sqlx::ConnectOptions;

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

fn isolated_database_failure(state: &Path, database_url: &str) -> String {
    let result = Command::new(env!("CARGO_BIN_EXE_autofactum-worker"))
        .env_clear()
        .env("AUTOFACUM_ISOLATED_PR_ONLY", "1")
        .env("AUTOFACUM_STATE_DIR", state)
        .env("DATABASE_URL", database_url)
        .output()
        .unwrap();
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

#[sqlx::test(migrations = "../storage/migrations")]
async fn isolated_pr_only_refuses_missing_schema_ledger_row(pool: sqlx::PgPool) {
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 22")
        .execute(&pool)
        .await
        .unwrap();
    let state = tempfile::tempdir().unwrap();
    let error =
        isolated_database_failure(state.path(), pool.connect_options().to_url_lossy().as_ref());
    assert!(error.contains("isolated PR-only worker schema verification failed"));
}

#[sqlx::test(migrations = "../storage/migrations")]
async fn isolated_pr_only_refuses_schema_checksum_drift(pool: sqlx::PgPool) {
    sqlx::query("UPDATE _sqlx_migrations SET checksum = $1 WHERE version = 22")
        .bind([0_u8; 32].as_slice())
        .execute(&pool)
        .await
        .unwrap();
    let state = tempfile::tempdir().unwrap();
    let error =
        isolated_database_failure(state.path(), pool.connect_options().to_url_lossy().as_ref());
    assert!(error.contains("isolated PR-only worker schema verification failed"));
}
