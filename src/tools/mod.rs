//! Tool registry. Each tool lives in its own module and exposes
//! `pub fn router() -> Router<AppState>`. Adding a tool means adding its module
//! here and merging its router below; existing tools stay untouched.

use axum::Router;

use crate::state::AppState;

pub fn router() -> Router<AppState> {
    Router::new()
}
