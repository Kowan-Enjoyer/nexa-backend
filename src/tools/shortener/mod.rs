//! URL shortener: `POST /api/links` creates a short link, `GET /{code}`
//! follows it and `GET /` sends visitors of the bare short domain to the site.

mod code;
mod handlers;
mod pages;
mod repo;
mod validate;

use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{get, post},
};

use crate::{config::Config, http, state::AppState};

/// A JSON body with a URL of at most 2048 characters and a short alias fits easily.
const CREATE_BODY_LIMIT_BYTES: usize = 8 * 1024;

pub fn router(config: &Config) -> Router<AppState> {
    let create = post(handlers::create_link)
        .route_layer(DefaultBodyLimit::max(CREATE_BODY_LIMIT_BYTES))
        .route_layer(http::rate_limit(
            config.links_rate_limit,
            config.trust_proxy_headers,
        ));

    Router::new()
        .route("/api/links", create)
        .route("/", get(handlers::root))
        .route("/{code}", get(handlers::follow_link))
}
