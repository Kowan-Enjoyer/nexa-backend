//! URL shortener HTTP tests. Tests in `mod db` need Postgres (`DATABASE_URL`);
//! the rest run anywhere. Locally without a database: `cargo test -- --skip db::`.

mod common;

use axum::http::{StatusCode, header};
use common::{FRONTEND_ORIGIN, SHORT_BASE, get, post_json, post_json_from, send, test_app};
use serde_json::json;

fn link_body(url: &str) -> String {
    json!({ "url": url }).to_string()
}

#[tokio::test]
async fn rejects_dangerous_and_invalid_urls_with_json_400() {
    for url in [
        "javascript:alert(1)",
        "data:text/html,hi",
        "example.com",
        "http://localhost:3000",
        "https://nxa.test/aB3xK9q",
        "https://api.nxa.test/",
    ] {
        let res = send(test_app(), post_json("/api/links", link_body(url))).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST, "{url}");
        assert_eq!(res.json()["code"], "invalid_url", "{url}");
        assert!(res.json()["error"].is_string());
    }
}

#[tokio::test]
async fn malformed_json_gets_a_json_400_not_plain_text() {
    for body in ["{not json", "{}", r#"{"url": 42}"#, ""] {
        let res = send(test_app(), post_json("/api/links", body)).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST, "{body:?}");
        assert_eq!(res.json()["code"], "invalid_json", "{body:?}");
    }
}

#[tokio::test]
async fn oversized_body_gets_a_json_413() {
    let url = format!("https://example.com/{}", "a".repeat(9 * 1024));
    let res = send(test_app(), post_json("/api/links", link_body(&url))).await;
    assert_eq!(res.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(res.json()["code"], "request_too_large");
}

#[tokio::test]
async fn rate_limit_allows_a_burst_then_answers_json_429() {
    let app = test_app();
    // Invalid URLs still count, and they don't need a database.
    for _ in 0..5 {
        let res = send(app.clone(), post_json("/api/links", link_body("nope"))).await;
        assert_eq!(res.status, StatusCode::BAD_REQUEST);
    }

    let mut request = post_json("/api/links", link_body("nope"));
    request
        .headers_mut()
        .insert(header::ORIGIN, FRONTEND_ORIGIN.parse().unwrap());
    let res = send(app.clone(), request).await;
    assert_eq!(res.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(res.json()["code"], "rate_limited");
    let retry_after: u64 = res.header(header::RETRY_AFTER).parse().unwrap();
    assert!((1..=7).contains(&retry_after), "Retry-After: {retry_after}");
    // The browser may only read Retry-After if CORS exposes it.
    assert_eq!(
        res.header(header::ACCESS_CONTROL_ALLOW_ORIGIN),
        FRONTEND_ORIGIN
    );
    let exposed = res
        .header(header::ACCESS_CONTROL_EXPOSE_HEADERS)
        .to_ascii_lowercase();
    assert!(exposed.contains("retry-after"), "exposed: {exposed}");

    // Another client is unaffected.
    let other = post_json_from("/api/links", link_body("nope"), [203, 0, 113, 9]);
    assert_eq!(send(app, other).await.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn paths_that_are_not_codes_get_html_404_without_a_database() {
    for path in ["/favicon.ico", "/abc", "/aB3-K9q", "/aB3xK9qq"] {
        let res = send(test_app(), get(path)).await;
        assert_eq!(res.status, StatusCode::NOT_FOUND, "{path}");
        assert!(res.header(header::CONTENT_TYPE).starts_with("text/html"));
        assert!(
            res.text().contains(FRONTEND_ORIGIN),
            "links back to the site"
        );
    }
}

#[tokio::test]
async fn bare_short_domain_redirects_to_the_frontend() {
    let res = send(test_app(), get("/")).await;
    assert_eq!(res.status, StatusCode::FOUND);
    assert_eq!(res.header(header::LOCATION), FRONTEND_ORIGIN);
}

mod db {
    use super::*;
    use common::app_with_db;
    use sqlx::PgPool;

    #[sqlx::test]
    async fn created_link_redirects_to_its_target(pool: PgPool) {
        let app = app_with_db(pool);
        let res = send(
            app.clone(),
            post_json("/api/links", link_body(" HTTPS://Example.com/a b ")),
        )
        .await;
        assert_eq!(res.status, StatusCode::CREATED);
        let body = res.json();
        let code = body["code"].as_str().unwrap();
        assert_eq!(code.len(), 7);
        assert!(code.bytes().all(|b| b.is_ascii_alphanumeric()));
        assert_eq!(body["short_url"], format!("{SHORT_BASE}/{code}"));
        assert_eq!(body["url"], "https://example.com/a%20b");

        let res = send(app, get(&format!("/{code}"))).await;
        assert_eq!(res.status, StatusCode::FOUND);
        assert_eq!(res.header(header::LOCATION), "https://example.com/a%20b");
        assert_eq!(res.header(header::REFERRER_POLICY), "no-referrer");
    }

    #[sqlx::test]
    async fn each_request_gets_its_own_code(pool: PgPool) {
        let app = app_with_db(pool);
        let mut codes = Vec::new();
        for _ in 0..2 {
            let res = send(
                app.clone(),
                post_json("/api/links", link_body("https://example.com/")),
            )
            .await;
            assert_eq!(res.status, StatusCode::CREATED);
            codes.push(res.json()["code"].as_str().unwrap().to_owned());
        }
        assert_ne!(codes[0], codes[1]);
    }

    #[sqlx::test]
    async fn unknown_code_gets_html_404(pool: PgPool) {
        let res = send(app_with_db(pool), get("/zzzzzzz")).await;
        assert_eq!(res.status, StatusCode::NOT_FOUND);
        assert!(res.header(header::CONTENT_TYPE).starts_with("text/html"));
        assert!(res.text().contains("Link not found"));
    }

    #[sqlx::test]
    async fn disabled_link_gets_html_410(pool: PgPool) {
        sqlx::query(
            "INSERT INTO links (code, target_url, disabled_at) \
             VALUES ('Gone123', 'https://example.com/', now())",
        )
        .execute(&pool)
        .await
        .unwrap();
        let res = send(app_with_db(pool), get("/Gone123")).await;
        assert_eq!(res.status, StatusCode::GONE);
        assert!(res.header(header::CONTENT_TYPE).starts_with("text/html"));
        assert!(res.text().contains("Link disabled"));
    }
}
