use std::sync::{Arc, Mutex};

use autofactum_github_adapter::{
    FileChange, GithubToken, GithubWriteApi, HttpGithubWriteApi, PullRequestPlan,
};
use axum::{
    Json, Router,
    body::Body,
    extract::State,
    http::{HeaderValue, Request, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::json;

#[derive(Default)]
struct MockState {
    requests: Mutex<Vec<String>>,
}

async fn handler(State(state): State<Arc<MockState>>, request: Request<Body>) -> Response {
    assert!(
        request
            .headers()
            .get("authorization")
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("Bearer "))
    );
    let method = request.method().as_str();
    let path = request.uri().path();
    state
        .requests
        .lock()
        .unwrap()
        .push(format!("{method} {path}"));

    let (status, body) = match (method, path) {
        ("GET", "/repos/example/autofactum/git/ref/heads/autofactum/feature-42") => {
            (StatusCode::NOT_FOUND, json!({"message": "not found"}))
        }
        ("GET", "/repos/example/autofactum/git/ref/heads/main") => {
            (StatusCode::OK, json!({"object": {"sha": "base-sha"}}))
        }
        ("POST", "/repos/example/autofactum/git/refs") => {
            (StatusCode::CREATED, json!({"object": {"sha": "base-sha"}}))
        }
        ("GET", "/repos/example/autofactum/git/commits/base-sha") => (
            StatusCode::OK,
            json!({"message": "base commit", "tree": {"sha": "base-tree"}}),
        ),
        ("POST", "/repos/example/autofactum/git/blobs") => {
            (StatusCode::CREATED, json!({"sha": "blob-sha"}))
        }
        ("POST", "/repos/example/autofactum/git/trees") => {
            (StatusCode::CREATED, json!({"sha": "tree-sha"}))
        }
        ("POST", "/repos/example/autofactum/git/commits") => {
            (StatusCode::CREATED, json!({"sha": "commit-sha"}))
        }
        ("PATCH", "/repos/example/autofactum/git/refs/heads/autofactum/feature-42") => {
            (StatusCode::OK, json!({"object": {"sha": "commit-sha"}}))
        }
        ("GET", "/repos/example/autofactum/pulls") => (StatusCode::OK, json!([])),
        ("POST", "/repos/example/autofactum/pulls") => (
            StatusCode::CREATED,
            json!({
                "number": 17,
                "html_url": "https://github.com/example/autofactum/pull/17"
            }),
        ),
        _ => (
            StatusCode::NOT_FOUND,
            json!({"message": format!("unhandled {method} {path}")}),
        ),
    };

    let mut response = (status, Json(body)).into_response();
    response.headers_mut().insert(
        "x-github-request-id",
        HeaderValue::from_static("MOCK-REQUEST-ID"),
    );
    response
}

#[tokio::test]
async fn http_adapter_follows_the_github_write_contract() {
    let state = Arc::new(MockState::default());
    let app = Router::new().fallback(handler).with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });

    let api = HttpGithubWriteApi::with_base_url(format!("http://{address}")).unwrap();
    let token = GithubToken::new("live-contract-token".into());
    let plan = PullRequestPlan {
        repository: "example/autofactum".into(),
        base_branch: "main".into(),
        head_branch: "autofactum/feature-42".into(),
        commit_message: "feat: implement issue 42".into(),
        title: "feat: implement issue 42".into(),
        body: "Governed adapter contract.".into(),
        files: vec![FileChange {
            path: "feature.txt".into(),
            content: "governed change".into(),
        }],
    }
    .normalized()
    .unwrap();

    let branch = api.ensure_branch(&token, &plan).await.unwrap();
    let commit = api
        .ensure_commit(&token, &plan, &branch.head_sha, "run:node")
        .await
        .unwrap();
    let push = api
        .push_branch(&token, &plan, &commit.commit_sha)
        .await
        .unwrap();
    let pull_request = api.ensure_pull_request(&token, &plan).await.unwrap();

    assert_eq!(branch.head_sha, "base-sha");
    assert_eq!(commit.commit_sha, "commit-sha");
    assert_eq!(pull_request.number, 17);
    assert!(!branch.request_ids.is_empty());
    assert!(!commit.request_ids.is_empty());
    assert!(!push.request_ids.is_empty());
    assert!(!pull_request.request_ids.is_empty());
    assert_eq!(state.requests.lock().unwrap().len(), 10);

    server.abort();
}
