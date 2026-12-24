use std::net::SocketAddr;

use anyhow::Context;
use autofactum_api::{ApiState, serve};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let address = std::env::var("AUTOFACUM_BIND")
        .unwrap_or_else(|_| "0.0.0.0:3000".into())
        .parse::<SocketAddr>()
        .context("AUTOFACUM_BIND must be a socket address")?;
    let database_url = std::env::var("DATABASE_URL").context("DATABASE_URL must be set")?;
    let database = autofactum_storage::connect_and_migrate(&database_url)
        .await
        .context("database startup migration failed")?;

    let state = ApiState::new(database);
    #[cfg(unix)]
    let state = if let Some(root) = std::env::var_os("AUTOFACUM_CANDIDATE_EVIDENCE_DOWNLOAD_ROOT") {
        #[cfg(not(feature = "docker-review-rehearsal"))]
        let state = state.with_candidate_evidence_downloads(std::path::Path::new(&root))?;
        #[cfg(feature = "docker-review-rehearsal")]
        let state = state
            .with_docker_review_rehearsal(std::path::Path::new(&root))
            .await?;
        state
    } else {
        state
    };
    serve(state, address).await
}
