mod discord_worker;

use std::{path::PathBuf, time::Duration};

use anyhow::Context;
use autofactum_discord_adapter::HttpDiscordApi;
use autofactum_worker::{Harness, TickOutcome};
use discord_worker::{DiscordTickOutcome, DiscordWorker};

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
    let discord = DiscordWorker::new(
        repository,
        pool,
        HttpDiscordApi::new()?,
        state_directory.join("secrets"),
    );

    println!("autofactum worker ready");
    loop {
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
