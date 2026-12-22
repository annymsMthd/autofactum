use anyhow::Context;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let database_url = std::env::var("DATABASE_URL").context("DATABASE_URL must be configured")?;

    let _database = autofactum_storage::connect_and_migrate(&database_url)
        .await
        .context("worker database startup failed")?;

    println!("autofactum worker ready");
    std::future::pending::<()>().await;
    Ok(())
}
