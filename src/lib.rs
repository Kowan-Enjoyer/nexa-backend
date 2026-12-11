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

use axum::{Json, Router, routing::get};
use serde_json::{Value, json};

use crate::{error::AppError, state::AppState};

pub fn build_app(state: AppState) -> Router {
    let config = state.config.clone();
    let router = Router::new()
        .route("/health", get(health))
        .merge(tools::router(&config))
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
