use anyhow::Context;
use axum::{Json, Router, routing::get};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let database_url = std::env::var("DATABASE_URL").context("DATABASE_URL must be configured")?;

    // Keep the pool alive for the process lifetime. The API does not bind a
    // listener unless every embedded migration has completed successfully.
    let _database = autofactum_storage::connect_and_migrate(&database_url)
        .await
        .context("database startup migration failed")?;

    let app = Router::new().route("/health", get(health));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000").await?;
    axum::serve(listener, app).await?;
    Ok(())
}

async fn health() -> Json<serde_json::Value> {
    Json(serde_json::json!({"status": "ok"}))
}
