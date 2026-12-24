use std::net::SocketAddr;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let address: SocketAddr = std::env::var("BIND_ADDR")
        .unwrap_or_else(|_| "0.0.0.0:4000".into())
        .parse()?;
    let enable_candidate = std::env::var("AUTOFACUM_LOCAL_CANDIDATE_RUNNER").as_deref() == Ok("1");
    anyhow::ensure!(
        !enable_candidate || address.ip().is_loopback(),
        "the candidate runner requires a loopback listener"
    );
    let app = autofactum_script_runner::router(enable_candidate)?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    axum::serve(listener, app).await?;
    Ok(())
}
