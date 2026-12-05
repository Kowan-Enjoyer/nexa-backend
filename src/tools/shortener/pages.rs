//! Small HTML pages for people who open a short link that doesn't work.
//! These are seen in a browser, so they are HTML rather than JSON.

use axum::{
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};

pub fn not_found(frontend_url: &str) -> Response {
    page(
        StatusCode::NOT_FOUND,
        "Link not found",
        "This short link doesn't exist. Check that it was copied completely.",
        frontend_url,
    )
}

pub fn gone(frontend_url: &str) -> Response {
    page(
        StatusCode::GONE,
        "Link disabled",
        "This short link has been disabled and no longer redirects anywhere.",
        frontend_url,
    )
}

fn page(status: StatusCode, title: &str, message: &str, frontend_url: &str) -> Response {
    let home = escape(frontend_url);
    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="robots" content="noindex">
<title>{title} · NEXA</title>
<style>
  body {{ font-family: system-ui, sans-serif; margin: 0; min-height: 100vh; display: grid; place-items: center; padding: 1.5rem; box-sizing: border-box; color: #111; background: #fff; }}
  main {{ max-width: 28rem; text-align: center; }}
  h1 {{ font-size: 1.5rem; margin: 0 0 .5rem; }}
  p {{ color: #555; line-height: 1.5; }}
  a {{ display: inline-block; margin-top: 1rem; padding: .6rem 1.1rem; border-radius: .5rem; background: #111; color: #fff; text-decoration: none; }}
  @media (prefers-color-scheme: dark) {{ body {{ color: #eee; background: #0a0a0a; }} p {{ color: #aaa; }} a {{ background: #eee; color: #111; }} }}
</style>
</head>
<body>
<main>
<h1>{title}</h1>
<p>{message}</p>
<a href="{home}">Go to NEXA</a>
</main>
</body>
</html>
"#
    );
    (
        status,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_html_special_characters() {
        assert_eq!(escape(r#"a&b<c>"d'"#), "a&amp;b&lt;c&gt;&quot;d&#39;");
    }
}
