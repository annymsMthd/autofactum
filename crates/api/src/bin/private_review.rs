#[cfg(unix)]
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    autofactum_api::serve_private().await
}
#[cfg(not(unix))]
fn main() {
    panic!("private review requires Unix sockets");
}
