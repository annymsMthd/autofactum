#[derive(serde::Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Grant {
    run: Uuid,
    serial: String,
    actor: String,
}

struct Enrollment {
    path: PathBuf,
    grant: Grant,
}

impl Enrollment {
    fn read(path: &std::path::Path) -> Option<Grant> {
        let meta = path.symlink_metadata().ok()?;
        if !meta.is_file() || meta.len() > 1024 || meta.permissions().mode() & 0o077 != 0 {
            return None;
        }
        let g: Grant = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        (!g.run.is_nil()
            && (2..=40).contains(&g.serial.len())
            && g.serial
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_lowercase())
            && (1..=64).contains(&g.actor.len())
            && g.actor
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
        .then_some(g)
    }

    fn authorize(&self, headers: &HeaderMap) -> Result<String, StatusCode> {
        let mut values = headers.get_all("x-review-certificate").iter();
        if values.next().map(|v| v.as_bytes()) != Some(self.grant.serial.as_bytes())
            || values.next().is_some()
            || headers.contains_key("x-canary-principal")
            || Self::read(&self.path).as_ref() != Some(&self.grant)
        {
            return Err(StatusCode::FORBIDDEN);
        }
        Ok(self.grant.actor.clone())
    }
}

/// Dedicated listener: never exposes TCP, migrates state or runs a publisher.
pub async fn serve_private() -> anyhow::Result<()> {
    use anyhow::{Context, ensure};
    ensure!(
        std::env::var("AUTOFACUM_PRIVATE_REVIEW").as_deref() == Ok("1"),
        "private review disabled"
    );
    ensure!(
        !cfg!(feature = "docker-review-rehearsal") && !cfg!(feature = "canary-review-decisions"),
        "do not combine with rehearsal features"
    );
    let path = PathBuf::from("/enrollment/reviewer.json");
    let grant = Enrollment::read(&path).context("invalid reviewer enrollment")?;
    let run = std::env::var("AUTOFACUM_REVIEW_RUN")?.parse::<Uuid>()?;
    ensure!(grant.run == run, "review scope mismatch");
    let dir = std::fs::symlink_metadata("/decision")?;
    ensure!(
        dir.is_dir() && dir.permissions().mode() & 0o777 == 0o700,
        "private socket directory required"
    );
    let pool = sqlx::PgPool::connect(&std::env::var("DATABASE_URL")?)
        .await
        .map_err(|_| anyhow::anyhow!("private database unavailable"))?;
    let app = router(Perimeter {
        repo: PgRunRepository::new(pool),
        run,
        root: "/candidate".into(),
        evidence: OfflineDockerEvidenceConfig {
            root: "/evidence".into(),
            tesseract: "/usr/bin/tesseract".into(),
            tessdata: "/usr/share/tesseract-ocr/5/tessdata".into(),
        },
        enrollment: Some(Enrollment { path, grant }),
        review: Mutex::new(None),
    });
    let socket = UnixListener::bind("/decision/review.sock")?;
    std::fs::set_permissions(
        "/decision/review.sock",
        std::fs::Permissions::from_mode(0o600),
    )?;
    axum::serve(socket, app).await?;
    Ok(())
}

#[test]
fn enrollment_requires_one_verified_serial_and_current_grant() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("reviewer.json");
    let run = Uuid::new_v4();
    let write = |actor: &str| {
        std::fs::write(
            &path,
            serde_json::json!({"actor":actor,"serial":"A012","run":run}).to_string(),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    write("reviewer-1");
    let auth = Enrollment {
        grant: Enrollment::read(&path).unwrap(),
        path: path.clone(),
    };
    let mut h = HeaderMap::new();
    assert!(auth.authorize(&h).is_err());
    h.insert("x-review-certificate", "A011".parse().unwrap());
    assert!(auth.authorize(&h).is_err());
    h.insert("x-review-certificate", "A012".parse().unwrap());
    assert_eq!(auth.authorize(&h).unwrap(), "reviewer-1");
    h.append("x-review-certificate", "A012".parse().unwrap());
    assert!(auth.authorize(&h).is_err());
    h.insert("x-review-certificate", "A012".parse().unwrap());
    h.insert("x-canary-principal", "canary-reviewer".parse().unwrap());
    assert!(auth.authorize(&h).is_err());
    h.remove("x-canary-principal");
    write("reviewer-2");
    assert!(auth.authorize(&h).is_err());
    write("reviewer-1");
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(auth.authorize(&h).is_err());
    std::fs::remove_file(&path).unwrap();
    assert!(auth.authorize(&h).is_err());
}
