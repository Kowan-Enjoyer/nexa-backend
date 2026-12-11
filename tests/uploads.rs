//! Upload pipeline tests through a test-only route that echoes what was
//! spooled. No database needed.

mod common;

use std::{fs, net::SocketAddr, path::Path};

use axum::{
    Json, Router,
    body::Body,
    extract::{ConnectInfo, Request, State},
    http::{StatusCode, header},
    routing::post,
};
use common::{TestResponse, lazy_pool, send, test_config_with};
use nexa_backend::{
    error::AppResult,
    state::AppState,
    upload::{self, FileKind, UploadRules},
};
use serde_json::{Value, json};
use tempfile::TempDir;

const IMAGES: UploadRules = UploadRules {
    accept: &[FileKind::Jpeg, FileKind::Png],
    what: "a JPG or PNG image",
    min_files: 1,
};

const PDFS: UploadRules = UploadRules {
    accept: &[FileKind::Pdf],
    what: "a PDF",
    min_files: 2,
};

const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, b'J', b'F', b'I', b'F'];
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
const PDF: &[u8] = b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n";
const MB: usize = 1024 * 1024;

/// Reports the spooled files, then drops the upload (deleting its directory)
/// before the response is sent.
async fn echo(state: &AppState, request: Request, rules: &UploadRules) -> AppResult<Json<Value>> {
    let upload = upload::spool(state, request, rules).await?;
    let files: Vec<Value> = upload
        .files
        .iter()
        .map(|file| {
            json!({
                "kind": file.kind.as_str(),
                "size": file.size,
                "name": file.name,
                "content": fs::read(&file.path).unwrap(),
                "in_dir": file.path.starts_with(upload.dir()),
            })
        })
        .collect();
    Ok(Json(json!({ "dir": upload.dir(), "files": files })))
}

struct Harness {
    app: Router,
    temp_root: TempDir,
}

impl Harness {
    /// Limits are small so tests stay fast: 3 files, 1 MB each, 2 MB total.
    /// `extra` overrides any of them.
    fn new() -> Self {
        Self::with(&[])
    }

    fn with(extra: &[(&str, &str)]) -> Self {
        let temp_root = tempfile::tempdir().unwrap();
        let temp_dir = temp_root.path().to_str().unwrap().to_owned();
        // `extra` comes first so it overrides the defaults below.
        let mut vars = extra.to_vec();
        vars.extend_from_slice(&[
            ("TEMP_DIR", temp_dir.as_str()),
            ("MAX_FILES_PER_REQUEST", "3"),
            ("MAX_FILE_SIZE_MB", "1"),
            ("MAX_REQUEST_SIZE_MB", "2"),
            // Rate limiting has its own test; don't trip it elsewhere.
            ("RATE_LIMIT_UPLOADS_BURST", "100"),
        ]);
        let config = test_config_with(&vars);
        let state = AppState::new(config.clone(), lazy_pool(&config));
        let routes = Router::new()
            .route(
                "/images",
                post(
                    |State(state): State<AppState>, request: Request| async move {
                        echo(&state, request, &IMAGES).await
                    },
                ),
            )
            .route(
                "/pdfs",
                post(
                    |State(state): State<AppState>, request: Request| async move {
                        echo(&state, request, &PDFS).await
                    },
                ),
            );
        let app = upload::protect(routes, &config).with_state(state);
        Self { app, temp_root }
    }

    async fn post(&self, path: &str, parts: &[Part<'_>]) -> TestResponse {
        let (content_type, body) = multipart(parts);
        self.send(path, &content_type, body).await
    }

    async fn send(&self, path: &str, content_type: &str, body: Vec<u8>) -> TestResponse {
        let mut request = Request::post(path)
            .header(header::CONTENT_TYPE, content_type)
            .header(header::CONTENT_LENGTH, body.len())
            .body(Body::from(body))
            .unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40_000))));
        send(self.app.clone(), request).await
    }

    /// Every request must clean up after itself, whatever the outcome.
    fn assert_no_leftovers(&self) {
        let leftovers: Vec<_> = fs::read_dir(self.temp_root.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert!(leftovers.is_empty(), "left behind: {leftovers:?}");
    }
}

struct Part<'a> {
    field: &'a str,
    name: Option<&'a str>,
    bytes: Vec<u8>,
}

fn file(name: &str, bytes: &[u8]) -> Part<'static> {
    Part {
        field: "files",
        name: Some(Box::leak(name.to_owned().into_boxed_str())),
        bytes: bytes.to_vec(),
    }
}

/// `bytes` padded with filler up to `size`.
fn sized(head: &[u8], size: usize) -> Vec<u8> {
    let mut bytes = head.to_vec();
    bytes.resize(size, b'.');
    bytes
}

fn multipart(parts: &[Part<'_>]) -> (String, Vec<u8>) {
    const BOUNDARY: &str = "nexa-test-boundary-7MA4YWxkTrZu0gW";
    let mut body = Vec::new();
    for part in parts {
        body.extend_from_slice(format!("--{BOUNDARY}\r\n").as_bytes());
        let disposition = match part.name {
            Some(name) => format!(
                "Content-Disposition: form-data; name=\"{}\"; filename=\"{name}\"\r\n",
                part.field
            ),
            None => format!(
                "Content-Disposition: form-data; name=\"{}\"\r\n",
                part.field
            ),
        };
        body.extend_from_slice(disposition.as_bytes());
        // Deliberately wrong: the server must ignore the client's type.
        body.extend_from_slice(b"Content-Type: application/octet-stream\r\n\r\n");
        body.extend_from_slice(&part.bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{BOUNDARY}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={BOUNDARY}"), body)
}

fn assert_error(res: &TestResponse, status: StatusCode, code: &str) {
    assert_eq!(res.status, status, "{}", String::from_utf8_lossy(&res.body));
    assert_eq!(res.json()["code"], code);
    assert!(res.json()["error"].is_string());
}

#[tokio::test]
async fn spools_files_in_order_with_their_detected_types() {
    let h = Harness::new();
    let res = h
        .post(
            "/images",
            &[
                file("b-second.png", PNG),
                file("a-first.jpg", JPEG),
                file("photo.png", &sized(PNG, 300_000)),
            ],
        )
        .await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.text());
    let body = res.json();
    let files = body["files"].as_array().unwrap();
    let summary: Vec<(&str, u64, &str)> = files
        .iter()
        .map(|f| {
            (
                f["kind"].as_str().unwrap(),
                f["size"].as_u64().unwrap(),
                f["name"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        [
            ("png", PNG.len() as u64, "b-second.png"),
            ("jpeg", JPEG.len() as u64, "a-first.jpg"),
            ("png", 300_000, "photo.png"),
        ]
    );
    assert_eq!(
        files[0]["content"],
        json!(PNG),
        "bytes are stored unchanged"
    );
    assert!(files.iter().all(|f| f["in_dir"] == true));

    let dir = Path::new(body["dir"].as_str().unwrap());
    assert!(
        dir.starts_with(h.temp_root.path()),
        "spooled under TEMP_DIR"
    );
    assert!(
        dir.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("nexa-")
    );
    assert!(!dir.exists(), "temp dir is removed after the response");
    h.assert_no_leftovers();
}

#[tokio::test]
async fn finds_a_pdf_signature_after_leading_junk() {
    let h = Harness::new();
    let mut late_header = vec![b' '; 600];
    late_header.extend_from_slice(PDF);
    let res = h
        .post("/pdfs", &[file("a.pdf", PDF), file("b.pdf", &late_header)])
        .await;
    assert_eq!(res.status, StatusCode::OK, "{}", res.text());
    assert_eq!(res.json()["files"][1]["kind"], "pdf");
    h.assert_no_leftovers();
}

#[tokio::test]
async fn rejects_files_whose_content_does_not_match() {
    let h = Harness::new();
    let res = h
        .post(
            "/images",
            &[file("ok.jpg", JPEG), file("notes.jpg", b"just some text")],
        )
        .await;
    assert_error(
        &res,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "unsupported_file_type",
    );
    assert_eq!(
        res.json()["error"],
        "File 2 (notes.jpg) isn't a JPG or PNG image."
    );

    // A real PDF is still the wrong kind for an image tool, and vice versa.
    let res = h.post("/images", &[file("doc.png", PDF)]).await;
    assert_error(
        &res,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "unsupported_file_type",
    );
    let res = h
        .post("/pdfs", &[file("a.pdf", PDF), file("b.pdf", PNG)])
        .await;
    assert_eq!(res.json()["error"], "File 2 (b.pdf) isn't a PDF.");

    // Too short to identify, including empty files.
    let res = h.post("/images", &[file("empty.png", b"")]).await;
    assert_error(
        &res,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "unsupported_file_type",
    );
    h.assert_no_leftovers();
}

#[tokio::test]
async fn rejects_a_file_over_the_size_limit() {
    let h = Harness::new();
    let res = h
        .post(
            "/images",
            &[
                file("small.jpg", JPEG),
                file("huge.png", &sized(PNG, MB + 1)),
            ],
        )
        .await;
    assert_error(&res, StatusCode::PAYLOAD_TOO_LARGE, "file_too_large");
    assert_eq!(
        res.json()["error"],
        "File 2 (huge.png) is larger than 1 MB."
    );
    h.assert_no_leftovers();
}

#[tokio::test]
async fn rejects_uploads_over_the_total_limit() {
    let h = Harness::new();
    // Each file is fine on its own; together they exceed 2 MB.
    let big = sized(JPEG, 900_000);
    let res = h
        .post(
            "/images",
            &[
                file("1.jpg", &big),
                file("2.jpg", &big),
                file("3.jpg", &big),
            ],
        )
        .await;
    assert_error(&res, StatusCode::PAYLOAD_TOO_LARGE, "request_too_large");
    assert_eq!(
        res.json()["error"],
        "The files are larger than 2 MB in total."
    );
    h.assert_no_leftovers();
}

#[tokio::test]
async fn refuses_an_oversized_declared_length_before_reading_it() {
    let h = Harness::new();
    let (content_type, mut body) = multipart(&[file("a.jpg", JPEG)]);
    // Claims far more than allowed; the body is never read.
    body.resize(4 * MB, b'.');
    let res = h.send("/images", &content_type, body).await;
    assert_error(&res, StatusCode::PAYLOAD_TOO_LARGE, "request_too_large");
    h.assert_no_leftovers();
}

#[tokio::test]
async fn rejects_too_many_files() {
    let h = Harness::new();
    let parts: Vec<_> = (1..=4).map(|i| file(&format!("{i}.png"), PNG)).collect();
    let res = h.post("/images", &parts).await;
    assert_error(&res, StatusCode::PAYLOAD_TOO_LARGE, "too_many_files");
    assert_eq!(
        res.json()["error"],
        "You can upload at most 3 files at once."
    );
    h.assert_no_leftovers();
}

#[tokio::test]
async fn rejects_unexpected_fields() {
    let h = Harness::new();
    let res = h
        .post(
            "/images",
            &[
                file("a.png", PNG),
                Part {
                    field: "comment",
                    name: None,
                    bytes: b"hello".to_vec(),
                },
            ],
        )
        .await;
    assert_error(&res, StatusCode::BAD_REQUEST, "unexpected_field");
    h.assert_no_leftovers();
}

#[tokio::test]
async fn needs_enough_files() {
    let h = Harness::new();
    let res = h.post("/images", &[]).await;
    assert_error(&res, StatusCode::BAD_REQUEST, "no_files");
    let res = h.post("/pdfs", &[file("only.pdf", PDF)]).await;
    assert_error(&res, StatusCode::BAD_REQUEST, "not_enough_files");
    assert_eq!(res.json()["error"], "Add at least 2 files.");
    h.assert_no_leftovers();
}

#[tokio::test]
async fn non_multipart_and_broken_bodies_get_json_400() {
    let h = Harness::new();
    let res = h
        .send("/images", "application/json", br#"{"files": []}"#.to_vec())
        .await;
    assert_error(&res, StatusCode::BAD_REQUEST, "invalid_multipart");

    let (content_type, body) = multipart(&[file("a.png", PNG)]);
    let truncated = body[..body.len() - 20].to_vec();
    let res = h.send("/images", &content_type, truncated).await;
    assert_error(&res, StatusCode::BAD_REQUEST, "invalid_multipart");
    h.assert_no_leftovers();
}

#[tokio::test]
async fn upload_routes_share_one_rate_limit() {
    let h = Harness::with(&[
        ("RATE_LIMIT_UPLOADS_BURST", "2"),
        ("RATE_LIMIT_UPLOADS_REFILL_SECS", "60"),
    ]);
    let res = h.post("/images", &[file("a.png", PNG)]).await;
    assert_eq!(res.status, StatusCode::OK);
    let res = h
        .post("/pdfs", &[file("a.pdf", PDF), file("b.pdf", PDF)])
        .await;
    assert_eq!(res.status, StatusCode::OK);

    let res = h.post("/images", &[file("a.png", PNG)]).await;
    assert_error(&res, StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    assert!(res.headers.contains_key(header::RETRY_AFTER));
    h.assert_no_leftovers();
}
