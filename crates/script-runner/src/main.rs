use std::{net::SocketAddr, path::PathBuf};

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
    let credential = if enable_candidate {
        let path = std::env::var_os("AUTOFACUM_CANDIDATE_RUNNER_TOKEN_FILE")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("CREDENTIALS_DIRECTORY")
                    .map(|directory| PathBuf::from(directory).join("candidate-runner-token"))
            })
            .ok_or_else(|| anyhow::anyhow!("candidate runner credential file is required"))?;
        Some(autofactum_script_runner::CandidateCredential::load(&path)?)
    } else {
        None
    };
    let app = autofactum_script_runner::router(credential)?;
    let listener = tokio::net::TcpListener::bind(address).await?;
    axum::serve(listener, app).await?;
    Ok(())
}
