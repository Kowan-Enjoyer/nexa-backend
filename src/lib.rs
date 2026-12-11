//! NEXA backend. `build_app` assembles the full HTTP application so that both
//! `main.rs` and the integration tests use exactly the same router.

pub mod config;
pub mod db;
pub mod error;
pub mod http;
pub mod jobs;
pub mod qpdf;
pub mod state;
pub mod telemetry;
mod tools;
pub mod upload;

use axum::{Json, Router, http::StatusCode, routing::get};
use serde_json::{Value, json};

use crate::{error::AppError, state::AppState};

pub fn build_app(state: AppState) -> Router {
    let config = state.config.clone();
    let router = Router::new()
        .route("/health", get(health))
        .merge(tools::router(&config))
        // After every route is registered: it applies to all of them.
        .method_not_allowed_fallback(method_not_allowed)
        .fallback(not_found)
        .with_state(state);
    http::apply_layers(router, &config)
}

/// Liveness check. Deliberately does not touch the database, so a database
/// blip doesn't make the host restart the service in a loop.
async fn health() -> Json<Value> {
    Json(json!({ "status": "ok" }))
}

async fn not_found() -> AppError {
    AppError::not_found()
}

/// axum's own 405 has an empty body; keep the JSON error format.
async fn method_not_allowed() -> AppError {
    AppError::client(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "This address doesn't accept that kind of request.",
    )
}
