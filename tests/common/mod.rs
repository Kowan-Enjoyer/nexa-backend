//! Shared helpers for integration tests. Each `tests/*.rs` file compiles this
//! module separately and may not use every helper, hence `allow(dead_code)`.
#![allow(dead_code)]

use std::{
    net::SocketAddr,
    path::{Path, PathBuf},
    process::Command,
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::ConnectInfo,
    http::{HeaderMap, Request, StatusCode, header},
};
use http_body_util::BodyExt;
use nexa_backend::{build_app, config::Config, state::AppState};
use sqlx::{PgPool, postgres::PgPoolOptions};
use tower::ServiceExt;

pub const FRONTEND_ORIGIN: &str = "http://localhost:3000";
pub const SHORT_BASE: &str = "https://nxa.test";

pub fn test_config() -> Config {
    test_config_with(&[])
}

/// The test config with some variables set or overridden.
pub fn test_config_with(extra: &[(&str, &str)]) -> Config {
    Config::from_lookup(|key| {
        if let Some((_, value)) = extra.iter().find(|(k, _)| *k == key) {
            return Some((*value).to_owned());
        }
        match key {
            "DATABASE_URL" => Some("postgres://nexa:nexa@localhost:5432/nexa".to_owned()),
            "CORS_ALLOWED_ORIGINS" | "FRONTEND_URL" => Some(FRONTEND_ORIGIN.to_owned()),
            "SHORT_LINK_BASE_URL" => Some(SHORT_BASE.to_owned()),
            "BLOCKED_LINK_HOSTS" => Some("api.nxa.test".to_owned()),
            _ => None,
        }
    })
    .expect("test config is valid")
}

/// A lazy pool: tests that never query the database don't need Postgres.
pub fn lazy_pool(config: &Config) -> PgPool {
    PgPoolOptions::new()
        .connect_lazy(&config.database_url)
        .expect("database URL parses")
}

/// Builds the app with a lazy pool: tests that never query the database don't
/// need Postgres running.
pub fn test_app() -> Router {
    app_with_db(lazy_pool(&test_config()))
}

/// Builds the app on a real pool, e.g. the one `#[sqlx::test]` provides.
pub fn app_with_db(db: PgPool) -> Router {
    build_app(AppState::new(test_config(), db))
}

pub fn get(uri: &str) -> Request<Body> {
    Request::get(uri).body(Body::empty()).unwrap()
}

/// A JSON POST from `127.0.0.1`. The per-IP rate limiter needs the peer
/// address, which `main.rs` provides through `ConnectInfo`.
pub fn post_json(uri: &str, body: impl Into<Body>) -> Request<Body> {
    post_json_from(uri, body, [127, 0, 0, 1])
}

pub fn post_json_from(uri: &str, body: impl Into<Body>, ip: [u8; 4]) -> Request<Body> {
    let mut request = Request::post(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.into())
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from((ip, 40_000))));
    request
}

pub struct TestResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl TestResponse {
    pub fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).expect("response body is JSON")
    }

    pub fn text(&self) -> &str {
        std::str::from_utf8(&self.body).expect("response body is UTF-8")
    }

    pub fn header(&self, name: impl header::AsHeaderName) -> &str {
        self.headers
            .get(name)
            .expect("header present")
            .to_str()
            .expect("header is ASCII")
    }
}

pub async fn send(app: Router, request: Request<Body>) -> TestResponse {
    let response = app.oneshot(request).await.expect("infallible");
    let status = response.status();
    let headers = response.headers().clone();
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body reads")
        .to_bytes();
    TestResponse {
        status,
        headers,
        body,
    }
}

/// One part of a `multipart/form-data` body.
pub struct Part {
    pub field: String,
    pub name: Option<String>,
    pub bytes: Vec<u8>,
}

/// A file in the `files` field, as browsers send it.
pub fn file(name: &str, bytes: &[u8]) -> Part {
    Part {
        field: "files".to_owned(),
        name: Some(name.to_owned()),
        bytes: bytes.to_vec(),
    }
}

/// Builds a multipart body; returns the `Content-Type` and the bytes.
pub fn multipart(parts: &[Part]) -> (String, Vec<u8>) {
    const BOUNDARY: &str = "nexa-test-boundary-7MA4YWxkTrZu0gW";
    let mut body = Vec::new();
    for part in parts {
        body.extend_from_slice(format!("--{BOUNDARY}\r\n").as_bytes());
        let disposition = match &part.name {
            Some(name) => format!(
                "Content-Disposition: form-data; name=\"{}\"; filename=\"{name}\"\r\n",
                part.field
            ),
            None => format!(
                "Content-Disposition: form-data; name=\"{}\"\r\n",
                part.field
            ),
        };
        body.extend_from_slice(disposition.as_bytes());
        // Deliberately generic: the server must ignore the client's type.
        body.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
        body.extend_from_slice(&part.bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={BOUNDARY}"), body)
}

/// A multipart POST from `127.0.0.1` (the rate limiter needs the peer address).
pub fn post_multipart(uri: &str, parts: &[Part]) -> Request<Body> {
    let (content_type, body) = multipart(parts);
    let mut request = Request::post(uri)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, body.len())
        .body(Body::from(body))
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40_000))));
    request
}

/// Writes a stand-in for an external program (e.g. qpdf) as a shell script
/// running `body`, and returns its directory (keep it alive) and path. The
/// script answers `--version` like the real program, which the startup check
/// and `wait_until_runnable` use.
pub fn fake_program(name: &str, body: &str) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(name);
    std::fs::write(
        &path,
        format!("#!/bin/sh\n[ \"$1\" = --version ] && exit 0\n{body}\n"),
    )
    .unwrap();
    make_executable(&path);
    wait_until_runnable(&path);
    (dir, path)
}

/// A freshly written program can't run while another thread's child process
/// still holds the write handle it inherited ("text file busy"). That clears
/// as soon as that child starts its own program.
fn wait_until_runnable(program: &Path) {
    for _ in 0..100 {
        if Command::new(program).arg("--version").status().is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("{} never became runnable", program.display());
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}
