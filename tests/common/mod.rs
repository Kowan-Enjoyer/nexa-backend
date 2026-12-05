//! Shared helpers for integration tests. Each `tests/*.rs` file compiles this
//! module separately and may not use every helper, hence `allow(dead_code)`.
#![allow(dead_code)]

use std::sync::Arc;

use axum::{
    Router,
    body::{Body, Bytes},
    http::{HeaderMap, Request, StatusCode},
};
use http_body_util::BodyExt;
use nexa_backend::{build_app, config::Config, state::AppState};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

pub const FRONTEND_ORIGIN: &str = "http://localhost:3000";

pub fn test_config() -> Config {
    Config::from_lookup(|key| match key {
        "DATABASE_URL" => Some("postgres://nexa:nexa@localhost:5432/nexa".to_owned()),
        "CORS_ALLOWED_ORIGINS" => Some(FRONTEND_ORIGIN.to_owned()),
        _ => None,
    })
    .expect("test config is valid")
}

/// Builds the app with a lazy pool: tests that never query the database don't
/// need Postgres running.
pub fn test_app() -> Router {
    let config = test_config();
    let db = PgPoolOptions::new()
        .connect_lazy(&config.database_url)
        .expect("database URL parses");
    build_app(AppState {
        config: Arc::new(config),
        db,
    })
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
