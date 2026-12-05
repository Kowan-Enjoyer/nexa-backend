//! Tool registry. Each tool lives in its own module and exposes
//! `pub fn router(config) -> Router<AppState>`. Adding a tool means adding its
//! module here and merging its router below; existing tools stay untouched.

mod shortener;

use axum::Router;

use crate::{config::Config, state::AppState};

pub fn router(config: &Config) -> Router<AppState> {
    Router::new().merge(shortener::router(config))
}
