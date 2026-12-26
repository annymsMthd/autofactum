mod discord_worker;
mod github_merge_worker;
mod human_approval_worker;
mod startup;

use std::{path::PathBuf, time::Duration};

use anyhow::Context;
use autofactum_discord_adapter::{DiscordReactionService, HttpDiscordApi, ReactionPollOutcome};
use autofactum_github_adapter::{
    HttpGithubMergeApi, HttpGithubWriteApi, StoredGithubCredentialProvider,
    StoredGithubMergeCredentialProvider,
};
use autofactum_worker::{Harness, TickOutcome};
use discord_worker::{DiscordTickOutcome, DiscordWorker};
use github_merge_worker::{GithubMergeTickOutcome, GithubMergeWorker};
use human_approval_worker::{HumanApprovalTickOutcome, HumanApprovalWorker};
use startup::WorkerMode;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args_os();
    args.next();
    if let Some(mode) = args.next() {
        #[cfg(unix)]
        if mode == "--reconcile-isolated-docker"
            || mode == "--reconcile-docker-review"
            || mode == "--describe-docker-review"
            || mode == "--describe-mixed-validation"
        {
            return reconcile_isolated_docker(
                args.collect(),
                mode == "--reconcile-docker-review" || mode == "--describe-docker-review",
                mode == "--describe-docker-review" || mode == "--describe-mixed-validation",
            )
            .await;
        }
        anyhow::bail!("unsupported worker arguments");
    }
    let mode = WorkerMode::parse(std::env::var_os("AUTOFACUM_ISOLATED_PR_ONLY").as_deref())?;
    let state_directory = match mode {
        WorkerMode::Standard => PathBuf::from(
            std::env::var("AUTOFACUM_STATE_DIR").unwrap_or_else(|_| "/var/lib/autofactum".into()),
        ),
        WorkerMode::IsolatedPrOnly => PathBuf::from(
            std::env::var_os("AUTOFACUM_STATE_DIR")
                .context("isolated PR-only worker requires explicit AUTOFACUM_STATE_DIR")?,
        ),
    };
    mode.validate_state(&state_directory)?;
    let database_url = std::env::var("DATABASE_URL").context("DATABASE_URL must be configured")?;
    let pool = match mode {
        WorkerMode::Standard => autofactum_storage::connect_and_verify_schema(&database_url)
            .await
            .context("worker database startup failed")?,
        // Never migrate an unverified database in the isolated path.
        WorkerMode::IsolatedPrOnly => {
            let pool = sqlx::PgPool::connect(&database_url).await.map_err(|_| {
                anyhow::anyhow!("isolated PR-only worker database connection failed")
            })?;
            autofactum_storage::verify_schema(&pool)
                .await
                .context("isolated PR-only worker schema verification failed")?;
            pool
        }
    };
    mode.check_database(&pool).await?;
    let factory_id = autofactum_storage::resolve_enabled_default_factory(&pool)
        .await
        .context("worker Factory scope resolution failed")?;
    let repository = autofactum_storage::PgRunRepository::new_for_factory(pool.clone(), factory_id);
    let factory_floor_base_url =
        std::env::var("FACTORY_FLOOR_BASE_URL").unwrap_or_else(|_| "http://127.0.0.1:3000".into());
    let script_runner_url =
        std::env::var("SCRIPT_RUNNER_URL").unwrap_or_else(|_| "http://script-runner:4000".into());
    let harness = Harness::new(
        repository.clone(),
        &state_directory,
        factory_floor_base_url,
        script_runner_url,
    )?;
    #[cfg(all(unix, feature = "docker-review-rehearsal"))]
    let harness = {
        match std::env::var("REHEARSAL_LITELLM_PORT") {
            Ok(port) => {
                relay_fixture("litellm", port.parse()?).await?;
            }
            Err(std::env::VarError::NotPresent) => {
                relay_fixture("a2a", std::env::var("REHEARSAL_A2A_PORT")?.parse()?).await?;
            }
            Err(error) => return Err(error.into()),
        }
        let github_port = relay_fixture("github", 0).await?;
        harness.with_docker_review_rehearsal(&state_directory, github_port)?
    };
    #[cfg(unix)]
    let harness = match std::env::var_os("AUTOFACUM_LITELLM_ENDPOINT") {
        Some(endpoint) => harness.with_litellm_producer(
            endpoint.to_str().context("invalid LiteLLM endpoint")?,
            std::env::var("AUTOFACUM_LITELLM_MODEL").context("missing LiteLLM model alias")?,
            std::env::var_os("AUTOFACUM_LITELLM_CREDENTIAL_FILE")
                .map(PathBuf::from)
                .context("missing LiteLLM credential file setting")?,
            match std::env::var("AUTOFACUM_LITELLM_PRIVATE_HTTP") {
                Ok(value) if value == "1" => true,
                Ok(value) if value == "0" => false,
                Err(std::env::VarError::NotPresent) => false,
                _ => anyhow::bail!("invalid LiteLLM private HTTP setting"),
            },
        )?,
        None => harness,
    };
    #[cfg(unix)]
    let harness = match std::env::var_os("AUTOFACUM_CANDIDATE_RUNNER_URL") {
        Some(url) => harness.with_candidate_runner(
            url.to_str().context("invalid candidate runner URL")?,
            &std::env::var_os("AUTOFACUM_CANDIDATE_RUNNER_TOKEN_FILE")
                .map(PathBuf::from)
                .unwrap_or_else(|| state_directory.join("secrets/candidate-runner-token")),
        )?,
        None => harness,
    };
    #[cfg(unix)]
    let harness = match std::env::var_os("AUTOFACUM_CANDIDATE_ROOT") {
        Some(root) => harness.with_candidate_provision(&PathBuf::from(root))?,
        None => harness,
    };
    #[cfg(unix)]
    let harness = match std::env::var_os("AUTOFACUM_CANDIDATE_EVIDENCE_ROOT") {
        Some(root) => harness.with_candidate_evidence(
            &PathBuf::from(root),
            PathBuf::from(
                std::env::var_os("AUTOFACUM_EVIDENCE_TESSERACT")
                    .context("missing evidence OCR executable")?,
            ),
            PathBuf::from(
                std::env::var_os("AUTOFACUM_EVIDENCE_TESSDATA")
                    .context("missing evidence OCR data path")?,
            ),
        )?,
        None => harness,
    };
    harness
        .verify_startup_readiness()
        .await
        .context("worker GitHub credential role readiness failed")?;
    let discord_api = HttpDiscordApi::new()?;
    let secret_directory = state_directory.join("secrets");
    let human_approval = HumanApprovalWorker::new(
        repository.clone(),
        pool.clone(),
        discord_api.clone(),
        secret_directory.clone(),
        HttpGithubWriteApi::new()?,
        StoredGithubCredentialProvider::new(
            repository.clone(),
            state_directory.join("secrets/github-app.pem"),
        ),
    );
    let github_merge = mode.merge_lane(|| {
        Ok(GithubMergeWorker::new(
            repository.clone(),
            pool.clone(),
            HttpGithubMergeApi::new()?,
            StoredGithubMergeCredentialProvider::new(
                repository.clone(),
                state_directory.join("secrets/github-merge-app.pem"),
            ),
        ))
    })?;
    let discord = DiscordWorker::new(
        repository.clone(),
        pool.clone(),
        discord_api.clone(),
        secret_directory.clone(),
    );
    let reactions = DiscordReactionService::new_with_repository(
        pool,
        discord_api,
        secret_directory,
        repository,
    );

    match mode {
        WorkerMode::Standard => println!("autofactum worker ready"),
        WorkerMode::IsolatedPrOnly => println!("autofactum isolated PR-only worker ready"),
    }
    loop {
        if let Err(error) = harness.verify_startup_readiness().await {
            eprintln!(
                "worker GitHub credential role readiness failed: {}",
                error.safe_message()
            );
            tokio::time::sleep(Duration::from_secs(10)).await;
            continue;
        }

        match reactions.poll_once().await {
            Ok(ReactionPollOutcome::Advanced) => continue,
            Ok(ReactionPollOutcome::Idle) => {}
            Err(error) => {
                eprintln!("Discord reaction poll failed: {error}");
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            }
        }

        match human_approval.tick().await {
            Ok(HumanApprovalTickOutcome::Advanced) => continue,
            Ok(HumanApprovalTickOutcome::Idle) => {}
            Err(error) => {
                eprintln!("human approval worker failed: {}", error.safe_message());
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            }
        }

        if let Some(github_merge) = &github_merge {
            match github_merge.tick().await {
                Ok(GithubMergeTickOutcome::Advanced) => continue,
                Ok(GithubMergeTickOutcome::Idle) => {}
                Err(error) => {
                    eprintln!("GitHub merge worker failed: {}", error.safe_message());
                    tokio::time::sleep(Duration::from_secs(10)).await;
                    continue;
                }
            }
        }

        match discord.tick().await {
            Ok(DiscordTickOutcome::Advanced) => continue,
            Ok(DiscordTickOutcome::Busy) => {
                tokio::time::sleep(Duration::from_millis(250)).await;
                continue;
            }
            Ok(DiscordTickOutcome::NotCandidate) => {}
            Err(error) => {
                eprintln!("worker tick failed: {}", error.safe_message());
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
            }
        }

        let outcome = match mode {
            WorkerMode::Standard => harness.tick().await,
            WorkerMode::IsolatedPrOnly => harness.tick_isolated_pr_only().await,
        };
        match outcome {
            Ok(TickOutcome::Imported(run_id)) => println!("imported run {}", run_id.into_uuid()),
            Ok(TickOutcome::Advanced) => {}
            Ok(TickOutcome::NotConfigured | TickOutcome::Idle) => {
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
            Err(error) => {
                eprintln!("worker tick failed: {}", error.safe_message());
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        }
    }
}

#[cfg(unix)]
async fn reconcile_isolated_docker(
    args: Vec<std::ffi::OsString>,
    review: bool,
    describe: bool,
) -> anyhow::Result<()> {
    use autofactum_worker::offline_docker::{OfflineDockerProfile, OfflineDockerState};

    let (machine, args) = match args.as_slice() {
        [flag, rest @ ..] if flag == "--status-v1" => (true, rest),
        rest => (false, rest),
    };
    let [run, slot, grant, profile] = args else {
        anyhow::bail!(
            "usage: autofactum-worker --reconcile-isolated-docker [--status-v1] RUN_UUID ABSOLUTE_SLOT GRANT_UUID build|browser|browser-evidence|rust-sql-v1"
        );
    };
    let parse_id = |value: &std::ffi::OsStr| {
        value
            .to_str()
            .and_then(|value| uuid::Uuid::parse_str(value).ok())
            .filter(|id| !id.is_nil())
            .context("expected a non-nil UUID")
    };
    let run_id = autofactum_domain::RunId::from_uuid(parse_id(run)?);
    let grant_id = parse_id(grant)?;
    let profile = match profile.to_str() {
        Some("rust-sql-v1") => OfflineDockerProfile::RustSql,
        Some("build") => OfflineDockerProfile::Build,
        Some("browser") => OfflineDockerProfile::Browser,
        Some("browser-evidence") => OfflineDockerProfile::BrowserEvidence,
        _ => anyhow::bail!(
            "expected explicit build, browser, browser-evidence or rust-sql-v1 profile"
        ),
    };
    anyhow::ensure!(
        !review || profile == OfflineDockerProfile::BrowserEvidence,
        "Docker review requires browser-evidence"
    );
    let slot = PathBuf::from(slot);
    let root = PathBuf::from(
        std::env::var_os("AUTOFACUM_CANDIDATE_ROOT")
            .context("AUTOFACUM_CANDIDATE_ROOT must be configured for offline reconciliation")?,
    );
    anyhow::ensure!(
        root.is_absolute() && slot.is_absolute(),
        "expected absolute private paths"
    );
    let evidence = if profile == OfflineDockerProfile::BrowserEvidence {
        let path = |key| {
            std::env::var_os(key)
                .map(PathBuf::from)
                .with_context(|| format!("missing {key}"))
        };
        Some(autofactum_worker::OfflineDockerEvidenceConfig {
            root: path("AUTOFACUM_CANDIDATE_EVIDENCE_ROOT")?,
            tesseract: path("AUTOFACUM_EVIDENCE_TESSERACT")?,
            tessdata: path("AUTOFACUM_EVIDENCE_TESSDATA")?,
        })
    } else {
        None
    };
    let database_url = std::env::var("DATABASE_URL").context("DATABASE_URL must be configured")?;
    // Only the already-provisioned database; do not start the standard worker
    // or acquire GitHub, Discord, script-runner or Docker clients.
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .context("offline worker database connection failed")?;
    let factory_id = autofactum_storage::resolve_enabled_default_factory(&pool)
        .await
        .context("offline worker Factory scope resolution failed")?;
    let repository = autofactum_storage::PgRunRepository::new_for_factory(pool, factory_id);
    if describe && !review {
        anyhow::ensure!(
            profile == OfflineDockerProfile::RustSql,
            "mixed validation profile required"
        );
        let proposed = autofactum_worker::describe_mixed_validation_run(
            repository, &root, run_id, &slot, grant_id,
        )
        .await
        .map_err(|error| anyhow::anyhow!("{}", error.safe_message()))?;
        println!("{}", serde_json::to_string(&proposed)?);
        return Ok(());
    }
    if describe {
        let grant = autofactum_worker::describe_docker_review_run(
            repository,
            &root,
            run_id,
            &slot,
            grant_id,
            evidence.context("missing Docker review evidence configuration")?,
        )
        .await
        .map_err(|error| anyhow::anyhow!("{}", error.safe_message()))?;
        println!("{}", serde_json::to_string(&grant)?);
        return Ok(());
    }
    let outcome = if review {
        autofactum_worker::reconcile_docker_review_run(
            repository,
            &root,
            run_id,
            &slot,
            grant_id,
            evidence.context("missing Docker review evidence configuration")?,
        )
        .await
    } else {
        autofactum_worker::reconcile_isolated_docker_run(
            repository, &root, run_id, &slot, grant_id, profile, evidence,
        )
        .await
    }
    .map_err(|error| anyhow::anyhow!("{}", error.safe_message()))?;
    if machine {
        match outcome.state {
            OfflineDockerState::AwaitingOperator => {
                println!("isolated-docker-v1 awaiting {}", outcome.staging_key);
            }
            OfflineDockerState::Claimed => println!("isolated-docker-v1 claimed"),
            OfflineDockerState::Passed => println!("isolated-docker-v1 passed"),
            OfflineDockerState::Failed => anyhow::bail!("isolated Docker test failed"),
        }
        return Ok(());
    }
    match outcome.state {
        OfflineDockerState::AwaitingOperator => println!("awaiting operator"),
        OfflineDockerState::Claimed => println!("operator claim pending or interrupted"),
        OfflineDockerState::Passed if review => println!("same-Run Docker review test passed"),
        OfflineDockerState::Passed => println!("isolated test node passed (offline only)"),
        OfflineDockerState::Failed => anyhow::bail!("isolated Docker test failed"),
    }
    Ok(())
}

// Only the rehearsal binary listens, only on container loopback, and
// forwards to fixed fixture sockets. No host TCP route or generic proxy.
#[cfg(all(unix, feature = "docker-review-rehearsal"))]
async fn relay_fixture(name: &'static str, port: u16) -> anyhow::Result<u16> {
    use tokio::net::{TcpListener, UnixStream};
    let path = format!("/rehearsal-peers/{name}.sock");
    anyhow::ensure!(std::fs::exists(&path)?, "missing rehearsal peer {name}");
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            let path = path.clone();
            tokio::spawn(async move {
                if let Ok(mut peer) = UnixStream::connect(path).await {
                    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut peer).await;
                }
            });
        }
    });
    Ok(port)
}
