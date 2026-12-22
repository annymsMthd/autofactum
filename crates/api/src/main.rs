use std::net::SocketAddr;

use anyhow::Context;
use autofactum_api::{ApiState, serve};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let database_url = std::env::var("DATABASE_URL").context("DATABASE_URL must be configured")?;
    let address = std::env::var("BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:3000".into())
        .parse::<SocketAddr>()
        .context("BIND_ADDR must be a socket address")?;

    let database = autofactum_storage::connect_and_migrate(&database_url)
        .await
        .context("database startup migration failed")?;

    serve(ApiState::new(database), address).await
}
