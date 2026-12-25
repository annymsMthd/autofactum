//! Isolated fake GitHub behind the exact same readback and App credential
//! clients as normal. No GitHub writes or catch-all proxy.
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use serde_json::{Value, json};

pub(super) async fn start() -> anyhow::Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    let token = uuid::Uuid::now_v7().simple().to_string();
    let app = Router::new()
        .route("/app/installations/1/access_tokens", post(issue))
        .route("/repos/fixture/repo/pulls/80", get(read))
        .route("/repos/fixture/repo/pulls/81", get(read_foreign))
        .with_state(token);
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(url)
}

async fn issue(
    State(token): State<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Result<(StatusCode, Json<Value>), StatusCode> {
    let signed = headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .is_some_and(|h| h.split('.').count() == 3);
    if !signed || body != json!({"repositories": ["repo"]}) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "token": token,
            "expires_at": "2099-01-01T00:00:00Z",
            "permissions": {"contents": "write", "issues": "write", "metadata": "read", "pull_requests": "write"}
        })),
    ))
}

async fn read(State(token): State<String>, headers: HeaderMap) -> Result<Json<Value>, StatusCode> {
    read_path(&token, &headers, "/rehearsal-pr/pull.json")
}

async fn read_foreign(
    State(token): State<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, StatusCode> {
    read_path(&token, &headers, "/rehearsal-pr/foreign-pull.json")
}

fn read_path(token: &str, headers: &HeaderMap, path: &str) -> Result<Json<Value>, StatusCode> {
    if headers
        .get("authorization")
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        != Some(token)
        || headers.get("cache-control").and_then(|h| h.to_str().ok()) != Some("no-cache, no-store")
    {
        return Err(StatusCode::FORBIDDEN);
    }
    // Read every time so the rehearsal can move the remote head without
    // touching the persisted Run, approval or evidence.
    let bytes = std::fs::read(path).map_err(|_| StatusCode::NOT_FOUND)?;
    serde_json::from_slice(&bytes)
        .map(Json)
        .map_err(|_| StatusCode::NOT_FOUND)
}
