//! Database access for links. Queries are checked at runtime and covered by
//! the integration tests in `tests/shortener.rs`.

use anyhow::{Context, bail};
use sqlx::PgPool;

/// How many random codes to try before giving up. With 62⁷ possible codes a
/// single collision is already very unlikely; five in a row means something
/// is wrong.
pub const MAX_CODE_ATTEMPTS: usize = 5;

/// Stores a link under `code`. Returns `false` if the code is already taken.
/// The primary key decides uniqueness, so concurrent requests can't race.
pub async fn insert(db: &PgPool, code: &str, target_url: &str) -> anyhow::Result<bool> {
    let inserted = sqlx::query_scalar::<_, String>(
        "INSERT INTO links (code, target_url) VALUES ($1, $2) \
         ON CONFLICT (code) DO NOTHING RETURNING code",
    )
    .bind(code)
    .bind(target_url)
    .fetch_optional(db)
    .await
    .context("could not insert link")?;
    Ok(inserted.is_some())
}

/// Stores a new link under a fresh code from `next_code` and returns the code.
pub async fn create(
    db: &PgPool,
    target_url: &str,
    mut next_code: impl FnMut() -> String,
) -> anyhow::Result<String> {
    for _ in 0..MAX_CODE_ATTEMPTS {
        let code = next_code();
        if insert(db, &code, target_url).await? {
            return Ok(code);
        }
        tracing::warn!(%code, "short code collision, retrying");
    }
    bail!("no free short code after {MAX_CODE_ATTEMPTS} attempts")
}

pub enum Lookup {
    Active { target_url: String },
    Disabled,
    Missing,
}

pub async fn find(db: &PgPool, code: &str) -> anyhow::Result<Lookup> {
    let row = sqlx::query_as::<_, (String, bool)>(
        "SELECT target_url, disabled_at IS NOT NULL FROM links WHERE code = $1",
    )
    .bind(code)
    .fetch_optional(db)
    .await
    .context("could not look up link")?;
    Ok(match row {
        Some((target_url, false)) => Lookup::Active { target_url },
        Some((_, true)) => Lookup::Disabled,
        None => Lookup::Missing,
    })
}

/// Need Postgres (`DATABASE_URL`). Locally without one: `cargo test -- --skip db::`.
#[cfg(test)]
mod db {
    use super::*;

    async fn seed(db: &PgPool, code: &str) {
        sqlx::query("INSERT INTO links (code, target_url) VALUES ($1, 'https://example.com/')")
            .bind(code)
            .execute(db)
            .await
            .unwrap();
    }

    #[sqlx::test]
    async fn retries_with_a_new_code_on_collision(pool: PgPool) {
        seed(&pool, "Taken01").await;
        let mut codes = ["Taken01", "Free001"].into_iter().map(String::from);
        let code = create(&pool, "https://example.org/", || codes.next().unwrap())
            .await
            .unwrap();
        assert_eq!(code, "Free001");
        assert!(matches!(
            find(&pool, "Free001").await.unwrap(),
            Lookup::Active { target_url } if target_url == "https://example.org/"
        ));
    }

    #[sqlx::test]
    async fn gives_up_after_max_attempts(pool: PgPool) {
        seed(&pool, "Taken01").await;
        let mut calls = 0;
        let result = create(&pool, "https://example.org/", || {
            calls += 1;
            "Taken01".to_owned()
        })
        .await;
        assert!(result.is_err());
        assert_eq!(calls, MAX_CODE_ATTEMPTS);
    }

    #[sqlx::test]
    async fn insert_reports_a_taken_code(pool: PgPool) {
        assert!(
            insert(&pool, "my-link", "https://example.org/")
                .await
                .unwrap()
        );
        assert!(
            !insert(&pool, "my-link", "https://example.net/")
                .await
                .unwrap()
        );
        assert!(matches!(
            find(&pool, "my-link").await.unwrap(),
            Lookup::Active { target_url } if target_url == "https://example.org/"
        ));
        // Codes are case-sensitive.
        assert!(
            insert(&pool, "My-Link", "https://example.net/")
                .await
                .unwrap()
        );
    }

    #[sqlx::test]
    async fn finds_missing_and_disabled_links(pool: PgPool) {
        assert!(matches!(
            find(&pool, "Nope000").await.unwrap(),
            Lookup::Missing
        ));
        seed(&pool, "Off0000").await;
        sqlx::query("UPDATE links SET disabled_at = now() WHERE code = 'Off0000'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches!(
            find(&pool, "Off0000").await.unwrap(),
            Lookup::Disabled
        ));
    }
}
