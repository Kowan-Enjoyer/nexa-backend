//! Tool registry. Each tool lives in its own module. Adding a tool means
//! adding its module here and merging its routes below; existing tools stay
//! untouched. File tools go inside `upload::protect`, so they share the upload
//! body limit and one upload rate limiter.

mod image_to_pdf;
mod merge_pdf;
mod shortener;

use axum::Router;

use crate::{config::Config, state::AppState, upload};

pub fn router(config: &Config) -> Router<AppState> {
    let file_tools = Router::new()
        .merge(image_to_pdf::routes())
        .merge(merge_pdf::routes());
    Router::new()
        .merge(shortener::router(config))
        .merge(upload::protect(file_tools, config))
}
