use std::net::SocketAddr;

use anyhow::Context;
use autofactum_api::ApiState;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let address = std::env::var("AUTOFACUM_BIND")
        .unwrap_or_else(|_| "0.0.0.0:3000".into())
        .parse::<SocketAddr>()
        .context("AUTOFACUM_BIND must be a socket address")?;
    let database_url = std::env::var("DATABASE_URL").context("DATABASE_URL must be set")?;
    let canary = match std::env::var("AUTOFACUM_CANARY_REVIEW_DECISIONS") {
        Ok(value) if value == "1" => true,
        Err(std::env::VarError::NotPresent) => false,
        _ => anyhow::bail!("invalid synthetic canary mode"),
    };
    if canary {
        #[cfg(all(unix, feature = "canary-review-decisions"))]
        {
            // Reject non-launcher connection targets before running migrations.
            let options = database_url
                .parse::<sqlx::postgres::PgConnectOptions>()
                .map_err(|_| anyhow::anyhow!("invalid synthetic canary database URL"))?;
            anyhow::ensure!(
                options.get_host() == "postgres"
                    && options.get_port() == 5432
                    && options.get_database() == Some("canary")
                    && options.get_username() == "canary"
                    && options.get_socket().is_none(),
                "synthetic canary requires the isolated Compose database"
            );
            let database = autofactum_storage::connect_and_verify_schema(&database_url).await?;
            return autofactum_api::canary_review_decisions::serve(database).await;
        }
        #[cfg(not(all(unix, feature = "canary-review-decisions")))]
        anyhow::bail!("synthetic canary mode is not compiled into this API");
    }
    #[cfg(all(unix, feature = "docker-review-rehearsal"))]
    {
        let run: uuid::Uuid = std::env::var("REHEARSAL_RUN")?.parse()?;
        let options = database_url
            .parse::<sqlx::postgres::PgConnectOptions>()
            .map_err(|_| anyhow::anyhow!("invalid rehearsal database URL"))?;
        anyhow::ensure!(
            !run.is_nil()
                && options.get_host() == "postgres"
                && options.get_port() == 5432
                && options.get_username() == "postgres"
                && options.get_socket().is_none()
                && options
                    .get_database()
                    .is_some_and(|db| db.starts_with("_sqlx_test_")),
            "continuous rehearsal requires the disposable Compose test database and selected Run"
        );
        let database = autofactum_storage::connect_and_verify_schema(&database_url).await?;
        let state = ApiState::new(database)
            .reconcile_startup()
            .await?
            .with_docker_review_rehearsal(std::path::Path::new("/evidence"))
            .await?;
        let candidate_root = std::env::var("REHEARSAL_CANDIDATE_ROOT")?.into();
        let evidence = autofactum_worker::OfflineDockerEvidenceConfig {
            root: std::env::var("REHEARSAL_EVIDENCE_ROOT")?.into(),
            tesseract: "/usr/bin/tesseract".into(),
            tessdata: "/usr/share/tesseract-ocr/5/tessdata".into(),
        };
        return autofactum_api::serve_docker_review_rehearsal(
            state,
            address,
            run,
            candidate_root,
            evidence,
        )
        .await;
    }
    #[cfg(not(all(unix, feature = "docker-review-rehearsal")))]
    {
        let database = autofactum_storage::connect_and_verify_schema(&database_url)
            .await
            .context("database schema verification failed")?;

        let state = ApiState::new(database).reconcile_startup().await?;
        #[cfg(unix)]
        let state =
            if let Some(root) = std::env::var_os("AUTOFACUM_CANDIDATE_EVIDENCE_DOWNLOAD_ROOT") {
                state.with_candidate_evidence_downloads(std::path::Path::new(&root))?
            } else {
                state
            };
        autofactum_api::serve(state, address).await
    }
}
