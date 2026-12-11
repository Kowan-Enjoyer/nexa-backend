//! Merge PDF: `POST /api/pdf/merge` joins PDFs, in the order sent, into one
//! PDF. The work is done by qpdf (`crate::qpdf`).

mod handlers;

use axum::{Router, routing::post};

use crate::state::AppState;

/// Routes only; the caller applies the shared upload limits and rate limiter.
pub fn routes() -> Router<AppState> {
    Router::new().route("/api/pdf/merge", post(handlers::merge))
}
