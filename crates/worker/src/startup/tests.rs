use super::*;

#[test]
fn isolated_pr_only_requires_explicit_valid_opt_in() {
    assert_eq!(WorkerMode::parse(None).unwrap(), WorkerMode::Standard);
    assert_eq!(
        WorkerMode::parse(Some(OsStr::new("0"))).unwrap(),
        WorkerMode::Standard
    );
    assert_eq!(
        WorkerMode::parse(Some(OsStr::new("1"))).unwrap(),
        WorkerMode::IsolatedPrOnly
    );
    for invalid in ["", "true", "yes", " 1", "01"] {
        assert!(WorkerMode::parse(Some(OsStr::new(invalid))).is_err());
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        assert!(WorkerMode::parse(Some(OsStr::from_bytes(b"\xff"))).is_err());
    }
}

#[test]
fn isolated_pr_only_never_constructs_merge_lane() {
    let lane = WorkerMode::IsolatedPrOnly
        .merge_lane::<()>(|| panic!("merge API and credentials must not be constructed"))
        .unwrap();
    assert!(lane.is_none());
    assert_eq!(WorkerMode::Standard.merge_lane(|| Ok(7)).unwrap(), Some(7));
}

#[test]
fn isolated_pr_only_rejects_active_staged_and_backup_keys_without_reading_them() {
    let state = tempfile::tempdir().unwrap();
    let mode = WorkerMode::IsolatedPrOnly;
    assert!(mode.validate_state(Path::new("relative")).is_err());
    assert!(mode.validate_state(&state.path().join("missing")).is_err());
    mode.validate_state(state.path()).unwrap();
    let secrets = state.path().join("secrets");
    fs::write(&secrets, b"not a directory").unwrap();
    assert!(mode.validate_state(state.path()).is_err());
    fs::remove_file(&secrets).unwrap();
    fs::create_dir(&secrets).unwrap();
    fs::write(secrets.join("github-app.pem"), b"ordinary fixture").unwrap();
    mode.validate_state(state.path()).unwrap();
    for name in [
        "github-merge-app.pem",
        "github-merge-app.pending-fixture",
        "github-merge-app.backup-fixture",
    ] {
        let file = secrets.join(name);
        fs::write(&file, b"not a real key").unwrap();
        assert_eq!(
            mode.validate_state(state.path()).unwrap_err().to_string(),
            "isolated PR-only worker refuses merge credential files"
        );
        fs::remove_file(file).unwrap();
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            secrets.join("missing"),
            secrets.join("github-merge-app.pem"),
        )
        .unwrap();
        assert!(mode.validate_state(state.path()).is_err());
    }
}

#[tokio::test]
async fn isolated_pr_only_rejects_unsafe_or_unreadable_database_state() {
    let mode = WorkerMode::IsolatedPrOnly;
    mode.validate_database(async || Ok((false, false)))
        .await
        .unwrap();
    for (state, message) in [
        (
            Ok((true, false)),
            "isolated PR-only worker refuses merge App configuration",
        ),
        (
            Ok((false, true)),
            "isolated PR-only worker refuses pending merge work",
        ),
        (
            Err(sqlx::Error::Protocol("synthetic private details".into())),
            "isolated PR-only worker cannot verify database state",
        ),
    ] {
        let error = mode.validate_database(async || state).await.unwrap_err();
        assert_eq!(format!("{error:#}"), message);
    }
    WorkerMode::Standard
        .validate_database(async || panic!("default must not run isolation check"))
        .await
        .unwrap();
}
