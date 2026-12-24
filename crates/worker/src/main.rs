mod discord_worker;
mod github_merge_worker;
mod human_approval_worker;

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

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let database_url = std::env::var("DATABASE_URL").context("DATABASE_URL must be configured")?;
    let pool = autofactum_storage::connect_and_migrate(&database_url)
        .await
        .context("worker database startup failed")?;
    let repository = autofactum_storage::PgRunRepository::new(pool.clone());
    let state_directory = PathBuf::from(
        std::env::var("AUTOFACUM_STATE_DIR").unwrap_or_else(|_| "/var/lib/autofactum".into()),
    );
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
    let github_merge = GithubMergeWorker::new(
        repository.clone(),
        pool.clone(),
        HttpGithubMergeApi::new()?,
        StoredGithubMergeCredentialProvider::new(
            repository.clone(),
            state_directory.join("secrets/github-merge-app.pem"),
        ),
    );
    let discord = DiscordWorker::new(
        repository,
        pool.clone(),
        discord_api.clone(),
        secret_directory.clone(),
    );
    let reactions = DiscordReactionService::new(pool, discord_api, secret_directory);

    println!("autofactum worker ready");
    loop {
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

        match github_merge.tick().await {
            Ok(GithubMergeTickOutcome::Advanced) => continue,
            Ok(GithubMergeTickOutcome::Idle) => {}
            Err(error) => {
                eprintln!("GitHub merge worker failed: {}", error.safe_message());
                tokio::time::sleep(Duration::from_secs(10)).await;
                continue;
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

        match harness.tick().await {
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
