#![cfg(target_os = "linux")]

use std::{
    fs,
    net::Ipv4Addr,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

use autofactum_script_runner::{CandidateCredential, CandidateProfile, router};
use serde_json::json;

fn token(root: &Path) -> PathBuf {
    let path = root.join("candidate-token");
    fs::write(&path, format!("{}\n", "b".repeat(64))).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    path
}

#[test]
fn candidate_mode_refuses_missing_invalid_and_public_configuration() {
    let root = tempfile::tempdir().unwrap();
    let path = token(root.path());
    let run = |address: &str, token: Option<&Path>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_autofactum-script-runner"));
        cmd.env_clear()
            .env("AUTOFACUM_LOCAL_CANDIDATE_RUNNER", "1")
            .env("BIND_ADDR", address);
        if let Some(token) = token {
            cmd.env("AUTOFACUM_CANDIDATE_RUNNER_TOKEN_FILE", token);
        }
        let output = cmd.output().unwrap();
        assert!(!output.status.success());
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(!diagnostic.contains(&"b".repeat(64)));
        assert!(!diagnostic.contains(root.path().to_str().unwrap()));
        diagnostic.into_owned()
    };
    assert!(run("127.0.0.1:0", None).contains("credential file is required"));
    assert!(run("127.0.0.1:0", Some(&root.path().join("missing"))).contains("missing or invalid"));
    assert!(run("0.0.0.0:0", Some(&path)).contains("requires a loopback listener"));
    let link = root.path().join("link");
    symlink(&path, &link).unwrap();
    assert!(CandidateCredential::load(&link).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(CandidateCredential::load(&path).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    for invalid in ["", "not a bearer token", &"b".repeat(65)] {
        fs::write(&path, invalid).unwrap();
        assert!(run("127.0.0.1:0", Some(&path)).contains("missing or invalid"));
    }
}

#[tokio::test]
#[ignore = "requires local Bubblewrap and prlimit"]
async fn candidate_tcp_rejects_unauthorized_before_deserializing() {
    use axum::{
        body::Body,
        http::{Request, StatusCode, header::AUTHORIZATION},
    };
    use std::time::Duration;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };

    let root = tempfile::tempdir().unwrap();
    let credential = CandidateCredential::load(&token(root.path())).unwrap();
    assert!(credential.authorization().is_sensitive());
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, router(Some(credential)).unwrap())
            .await
            .unwrap()
    });

    // Send headers only. A handler that buffers/parses first cannot respond
    // until the declared body arrives (or the request times out).
    let mut stream = TcpStream::connect(address).await.unwrap();
    stream.write_all(b"POST /execute-candidate HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: 1024\r\n\r\n").await.unwrap();
    let mut prefix = [0; 12];
    tokio::time::timeout(Duration::from_secs(2), stream.read_exact(&mut prefix))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&prefix, b"HTTP/1.1 401");

    let client = LocalHttp(address);
    let payload = json!({
        "machine": "script.shell", "script": "printf true", "args": [],
        "timeout_seconds": 2, "input": null, "source": []
    });
    let good = format!("Bearer {}", "b".repeat(64));
    let bad = format!("Bearer {}", "f".repeat(64));
    for headers in [vec![], vec![bad.as_str()], vec![&good, &good]] {
        let mut request = Request::post("/execute-candidate");
        for header in headers {
            request = request.header(AUTHORIZATION, header);
        }
        assert_eq!(
            client
                .status(request.body(Body::from(payload.to_string())).unwrap())
                .await,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        client
            .status(
                Request::post("/execute-candidate")
                    .header(AUTHORIZATION, &good)
                    .body(Body::from("{"))
                    .unwrap()
            )
            .await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        client
            .status(
                Request::post("/execute")
                    .header(AUTHORIZATION, &good)
                    .body(Body::empty())
                    .unwrap()
            )
            .await,
        StatusCode::NOT_FOUND
    );
    for (auth, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(&good), StatusCode::OK),
    ] {
        let mut request = Request::get("/execute-candidate");
        if let Some(auth) = auth {
            request = request.header(AUTHORIZATION, auth);
        }
        assert_eq!(
            client.status(request.body(Body::empty()).unwrap()).await,
            expected
        );
    }
    for profile in [CandidateProfile::Build, CandidateProfile::Browser] {
        let mut request = payload.clone();
        request["profile"] = json!(profile.identity());
        request["binding"] = json!({
            "candidate_sha256": "a".repeat(64),
            "runtime_sha256": "b".repeat(64),
        });
        assert_eq!(
            client
                .status(
                    Request::post("/execute-candidate")
                        .header(AUTHORIZATION, &good)
                        .body(Body::from(request.to_string()))
                        .unwrap()
                )
                .await,
            StatusCode::BAD_REQUEST
        );
    }
    server.abort();
}

struct LocalHttp(std::net::SocketAddr);

impl LocalHttp {
    async fn status(&self, request: axum::extract::Request) -> axum::http::StatusCode {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (parts, body) = request.into_parts();
        let body = axum::body::to_bytes(body, 1024).await.unwrap();
        let mut stream = tokio::net::TcpStream::connect(self.0).await.unwrap();
        let mut wire = format!(
            "{} {} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
            parts.method,
            parts.uri,
            body.len()
        );
        for (name, value) in &parts.headers {
            wire.push_str(&format!("{name}: {}\r\n", value.to_str().unwrap()));
        }
        wire.push_str("\r\n");
        stream.write_all(wire.as_bytes()).await.unwrap();
        stream.write_all(&body).await.unwrap();
        let mut prefix = [0; 12];
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            stream.read_exact(&mut prefix),
        )
        .await
        .unwrap()
        .unwrap();
        axum::http::StatusCode::from_bytes(&prefix[9..]).unwrap()
    }
}
