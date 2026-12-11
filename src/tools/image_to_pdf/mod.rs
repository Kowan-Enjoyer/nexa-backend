//! Image to PDF: `POST /api/pdf/from-images` turns JPG/PNG images, in the
//! order sent, into one PDF.

mod convert;
mod handlers;

use axum::{Router, routing::post};

use crate::state::AppState;

/// Routes only; the caller applies the shared upload limits and rate limiter.
pub fn routes() -> Router<AppState> {
    Router::new().route("/api/pdf/from-images", post(handlers::from_images))
}
