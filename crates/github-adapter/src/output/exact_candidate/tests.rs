use super::*;
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    response::{IntoResponse, Response},
};
use std::sync::Mutex;

const PARENT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const BASE_TREE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const TREE: &str = "cccccccccccccccccccccccccccccccccccccccc";
const HEAD: &str = "dddddddddddddddddddddddddddddddddddddddd";
const BLOB: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const BRANCH: &str = "autofactum/artifact-run-node";
const REPO: &str = "test-org/repo";
const BASE: &str = "release/main";
const MESSAGE: &str = "exact change\n\n[autofactum:artifact-pr:v1:abababababababababababababababababababababababababababababababab]";

struct Fixture {
    plan: PullRequestPlan,
    modes: BTreeMap<String, String>,
}

impl Fixture {
    fn new() -> Self {
        Self {
            plan: PullRequestPlan {
                repository: REPO.into(),
                base_branch: BASE.into(),
                head_branch: BRANCH.into(),
                commit_message: "exact change".into(),
                title: "Exact candidate".into(),
                body: "Review this tree.".into(),
                files: vec![FileChange {
                    path: "nested/build.sh".into(),
                    content: "echo café\r\n".into(),
                }],
            },
            modes: BTreeMap::from([("nested/build.sh".into(), "100755".into())]),
        }
    }

    fn action(&self) -> ExactCandidatePr<'_> {
        ExactCandidatePr {
            plan: &self.plan,
            parent: PARENT,
            tree: TREE,
            modes: &self.modes,
            action_digest: [0xab; 32],
        }
    }
}

struct Credentials;
impl GithubTargetPublicationCredential for Credentials {}

impl GithubCredentialProvider for Credentials {
    async fn resolve(&self, repository: &str) -> Result<GithubToken, GithubOutputError> {
        assert_eq!(repository, REPO);
        Ok(GithubToken::new("mock-only".into()))
    }
}

#[derive(Default)]
struct Remote {
    mode: &'static str,
    base_advanced: bool,
    branch: bool,
    commit: bool,
    pr: bool,
    writes: Vec<String>,
}

fn reference(name: &str, sha: &str) -> Value {
    json!({"ref": format!("refs/heads/{name}"), "object": {"type": "commit", "sha": sha}})
}

fn candidate_commit() -> Value {
    json!({"sha": HEAD, "tree": {"sha": TREE}, "parents": [{"sha": PARENT}], "message": MESSAGE})
}

fn pull() -> Value {
    json!({
        "number": 42, "html_url": format!("https://github.com/{REPO}/pull/42"),
        "title": "Exact candidate", "body": "Review this tree.",
        "head": {"ref": BRANCH, "sha": HEAD, "repo": {"full_name": REPO}},
        "base": {"ref": BASE, "sha": PARENT, "repo": {"full_name": REPO}},
        "state": "closed",
    })
}

fn response(status: StatusCode, value: Value) -> Response {
    (status, axum::Json(value)).into_response()
}

async fn handler(State(state): State<Arc<Mutex<Remote>>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    assert_eq!(parts.headers["authorization"], "Bearer mock-only");
    let path = parts
        .uri
        .path()
        .strip_prefix("/repos/test-org/repo")
        .unwrap();
    let body = to_bytes(body, 16 * 1024).await.unwrap();
    let mut state = state.lock().unwrap();
    if parts.method == Method::GET {
        let value = match path {
            "/git/ref/heads/release/main" => {
                reference(BASE, if state.base_advanced { HEAD } else { PARENT })
            }
            "/git/ref/heads/autofactum/artifact-run-node" if state.branch => {
                reference(BRANCH, HEAD)
            }
            "/git/ref/heads/autofactum/artifact-run-node" => {
                return StatusCode::NOT_FOUND.into_response();
            }
            "/git/commits/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa" => {
                json!({"sha": PARENT, "tree": {"sha": BASE_TREE}, "parents": [], "message": "base"})
            }
            "/git/commits/dddddddddddddddddddddddddddddddddddddddd" if state.commit => {
                let mut commit = candidate_commit();
                match state.mode {
                    "foreign-lineage" => commit["message"] = json!("other"),
                    "other-parent" => commit["parents"] = json!([{"sha": PARENT}, {"sha": BLOB}]),
                    "other-tree" => commit["tree"]["sha"] = json!(BASE_TREE),
                    _ => {}
                }
                commit
            }
            "/pulls" => {
                assert_eq!(
                    parts.uri.query().unwrap(),
                    "state=all&head=test-org%3Aautofactum%2Fartifact-run-node&per_page=100"
                );
                if state.mode == "unreadable" {
                    return StatusCode::FORBIDDEN.into_response();
                }
                if state.mode == "paginated" {
                    return (
                        [(
                            reqwest::header::LINK,
                            "<http://fixture.invalid>; rel=\"next\"",
                        )],
                        axum::Json(json!([])),
                    )
                        .into_response();
                }
                let mut pull = pull();
                if state.mode == "foreign-pr" {
                    pull["head"]["repo"]["full_name"] = json!("unrelated/repo");
                }
                if state.mode == "retargeted" {
                    pull["base"]["ref"] = json!("other");
                }
                if state.mode == "ambiguous" {
                    json!([pull, pull])
                } else if state.pr {
                    json!([pull])
                } else {
                    json!([])
                }
            }
            _ => panic!("unexpected GET {path}"),
        };
        return ([("x-github-request-id", "fixture-id")], axum::Json(value)).into_response();
    }
    assert_eq!(parts.method, Method::POST);
    state.writes.push(path.into());
    let body: Value = serde_json::from_slice(&body).unwrap();
    let result = match path {
        "/git/blobs" => {
            assert_eq!(
                body,
                json!({"content": STANDARD.encode("echo café\r\n"), "encoding": "base64"})
            );
            json!({"sha": BLOB})
        }
        "/git/trees" => {
            assert_eq!(
                body,
                json!({
                    "base_tree": BASE_TREE,
                    "tree": [{"path": "nested/build.sh", "mode": "100755", "type": "blob", "sha": BLOB}]
                })
            );
            json!({"sha": if state.mode == "wrong-tree" { BASE_TREE } else { TREE }})
        }
        "/git/commits" => {
            assert_eq!(
                body,
                json!({"tree": TREE, "parents": [PARENT], "message": MESSAGE})
            );
            state.commit = true;
            if state.mode == "base-drift-before-ref" {
                state.base_advanced = true;
            }
            if state.mode == "branch-drift-before-ref" {
                state.branch = true;
            }
            let mut commit = candidate_commit();
            if state.mode == "wrong-commit-parent" {
                commit["parents"] = json!([{"sha": BASE_TREE}]);
            }
            commit
        }
        "/git/refs" => {
            assert!(!state.branch);
            assert_eq!(
                body,
                json!({"ref": format!("refs/heads/{BRANCH}"), "sha": HEAD})
            );
            state.branch = true;
            if state.mode == "base-drift-before-pr" {
                state.base_advanced = true;
            }
            reference(BRANCH, HEAD)
        }
        "/pulls" => {
            assert!(state.branch && !state.pr);
            assert_eq!(
                body,
                json!({"head": BRANCH, "base": BASE, "title": "Exact candidate", "body": "Review this tree."})
            );
            state.pr = true;
            if state.mode == "lost-ack" {
                // GitHub accepted the POST, but the client cannot decode the
                // truncated acknowledgement body.
                return (StatusCode::CREATED, Body::from("{")).into_response();
            }
            pull()
        }
        _ => panic!("unexpected POST {path}"),
    };
    response(StatusCode::CREATED, result)
}

struct Server {
    api: ExactGithubPublisher<Credentials>,
    state: Arc<Mutex<Remote>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn server(remote: Remote) -> Server {
    let state = Arc::new(Mutex::new(remote));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut api = ExactGithubPublisher::new(Arc::new(Credentials)).unwrap();
    api.api.base_url = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(handler).with_state(state.clone());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Server { api, state, task }
}

#[tokio::test]
async fn exact_success_and_lost_ack_reconcile_same_closed_pr_read_only() {
    let fixture = Fixture::new();
    for mode in ["success", "lost-ack"] {
        let server = server(Remote {
            mode,
            ..Remote::default()
        })
        .await;
        let api = &server.api;
        let action = fixture.action();
        assert_eq!(
            api.observe(action).await,
            Ok(ExactPrState::Absent {
                base_sha: PARENT.into()
            })
        );
        let result = api.submit_once(action, || async { Ok(()) }).await;
        assert_eq!(
            result,
            if mode == "success" {
                Ok(())
            } else {
                Err(ExactPrError::Unresolved)
            }
        );
        for _ in 0..2 {
            let ExactPrState::Present(result) = api.observe(action).await.unwrap() else {
                panic!("missing exact PR");
            };
            assert_eq!(result.commit_sha, HEAD);
            assert_eq!(result.pull_request_number, 42);
            assert_eq!(result.provider_request_ids, ["fixture-id"]);
        }
        assert_eq!(
            server.state.lock().unwrap().writes,
            [
                "/git/blobs",
                "/git/trees",
                "/git/commits",
                "/git/refs",
                "/pulls"
            ]
        );
    }
}

#[tokio::test]
async fn exact_drift_stops_before_next_publication_step() {
    let fixture = Fixture::new();
    for (mode, writes) in [
        ("initial-base-drift", 0),
        ("wrong-tree", 2),
        ("wrong-commit-parent", 3),
        ("base-drift-before-ref", 3),
        ("branch-drift-before-ref", 3),
        ("base-drift-before-pr", 4),
    ] {
        let server = server(Remote {
            mode,
            base_advanced: mode == "initial-base-drift",
            ..Remote::default()
        })
        .await;
        assert_eq!(
            server
                .api
                .submit_once(fixture.action(), || async { Ok(()) })
                .await,
            Err(ExactPrError::Drift),
            "{mode}"
        );
        let remote = server.state.lock().unwrap();
        assert_eq!(remote.writes.len(), writes, "{mode}");
        assert!(!remote.pr);
    }
}

#[tokio::test]
async fn exact_observation_rejects_partial_conflicting_and_unreadable_state() {
    let fixture = Fixture::new();
    for mode in [
        "branch-only",
        "pr-only",
        "ambiguous",
        "foreign-pr",
        "retargeted",
        "foreign-lineage",
        "other-parent",
        "other-tree",
        "unreadable",
        "paginated",
    ] {
        let server = server(Remote {
            mode,
            branch: mode != "pr-only",
            commit: true,
            pr: mode != "branch-only",
            ..Remote::default()
        })
        .await;
        let expected = if matches!(mode, "unreadable" | "paginated") {
            Err(ExactPrError::Unresolved)
        } else {
            Ok(ExactPrState::Conflict)
        };
        assert_eq!(
            server.api.observe(fixture.action()).await,
            expected,
            "{mode}"
        );
        assert!(server.state.lock().unwrap().writes.is_empty());
    }
}
