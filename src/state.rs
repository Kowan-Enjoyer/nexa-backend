use std::sync::Arc;

use sqlx::PgPool;

use crate::{config::Config, jobs::Jobs};

/// Shared application state, cloned cheaply into every handler.
#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub db: PgPool,
    /// Concurrency cap for file processing, shared by every tool.
    pub jobs: Jobs,
}

impl AppState {
    pub fn new(config: Config, db: PgPool) -> Self {
        Self {
            jobs: Jobs::new(config.job_limits),
            config: Arc::new(config),
            db,
        }
    }
}
