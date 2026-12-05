use std::time::Duration;

use anyhow::Context;
use sqlx::{PgPool, postgres::PgPoolOptions};

/// Connects to Postgres. The URL is never logged because it contains the password.
pub async fn connect(database_url: &str) -> anyhow::Result<PgPool> {
    PgPoolOptions::new()
        .max_connections(10)
        .acquire_timeout(Duration::from_secs(5))
        .connect(database_url)
        .await
        .context("could not connect to Postgres (is it running? check DATABASE_URL)")
}

/// Applies the migrations embedded from `migrations/` at compile time.
/// sqlx holds an advisory lock while migrating, so concurrent instances are safe.
pub async fn migrate(pool: &PgPool) -> anyhow::Result<()> {
    sqlx::migrate!()
        .run(pool)
        .await
        .context("database migration failed")
}
