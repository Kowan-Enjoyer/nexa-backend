//! `POST /api/pdf/merge` through the full app. No database needed.
//!
//! Merging runs the real qpdf (`QPDF_PATH`, default `qpdf`). CI installs it;
//! locally: `sudo apt install qpdf`. Test PDFs are generated, not committed.

mod common;

use std::{path::Path, process::Command};

use axum::{
    Router,
    http::{StatusCode, header},
};
use common::{Part, TestResponse, file, lazy_pool, post_multipart, send, test_config_with};
use nexa_backend::{build_app, state::AppState};
use pdf_writer::{
    Content, Finish, Name, Pdf, Rect, Ref, Str, TextStr,
    types::{AnnotationFlags, FieldType},
};
use tempfile::TempDir;

const ROUTE: &str = "/api/pdf/merge";

fn qpdf_program() -> String {
    std::env::var("QPDF_PATH").unwrap_or_else(|_| "qpdf".to_owned())
}

struct Harness {
    app: Router,
    temp_root: TempDir,
}

impl Harness {
    fn new() -> Self {
        Self::with(&[])
    }

    fn with(extra: &[(&str, &str)]) -> Self {
        // The backend's log (incl. qpdf's messages) is printed for failing tests.
        let _ = tracing_subscriber::fmt()
            .with_env_filter("nexa_backend=debug")
            .with_test_writer()
            .try_init();
        let temp_root = tempfile::tempdir().unwrap();
        let qpdf = qpdf_program();
        let mut vars = vec![
            ("TEMP_DIR", temp_root.path().to_str().unwrap()),
            ("RATE_LIMIT_UPLOADS_BURST", "100"),
            ("QPDF_PATH", qpdf.as_str()),
        ];
        vars.retain(|(key, _)| !extra.iter().any(|(k, _)| k == key));
        vars.extend_from_slice(extra);
        let config = test_config_with(&vars);
        let state = AppState::new(config.clone(), lazy_pool(&config));
        Self {
            app: build_app(state),
            temp_root,
        }
    }

    async fn merge(&self, parts: &[Part]) -> TestResponse {
        send(self.app.clone(), post_multipart(ROUTE, parts)).await
    }

    fn assert_no_leftovers(&self) {
        let left = std::fs::read_dir(self.temp_root.path()).unwrap().count();
        assert_eq!(left, 0, "temp files left behind");
    }
}

/// A PDF with one page per marker; each page shows its marker as text.
fn pdf_with_pages(markers: &[&str]) -> Vec<u8> {
    build_pdf(markers, false)
}

/// Like `pdf_with_pages`, plus a text form field "name" (value "Ada") on the
/// first page.
fn pdf_with_form(markers: &[&str]) -> Vec<u8> {
    build_pdf(markers, true)
}

fn build_pdf(markers: &[&str], with_form: bool) -> Vec<u8> {
    let catalog_id = Ref::new(1);
    let tree_id = Ref::new(2);
    let font_id = Ref::new(3);
    let field_id = Ref::new(4);
    let page_ids: Vec<Ref> = (0..markers.len())
        .map(|i| Ref::new(10 + 2 * i as i32))
        .collect();

    let mut pdf = Pdf::new();
    let mut catalog = pdf.catalog(catalog_id);
    catalog.pages(tree_id);
    if with_form {
        catalog.form().fields([field_id]);
    }
    catalog.finish();
    pdf.pages(tree_id)
        .kids(page_ids.iter().copied())
        .count(markers.len() as i32);
    pdf.type1_font(font_id).base_font(Name(b"Helvetica"));

    for (i, (marker, page_id)) in markers.iter().zip(&page_ids).enumerate() {
        let content_id = Ref::new(page_id.get() + 1);
        let mut page = pdf.page(*page_id);
        page.media_box(Rect::new(0.0, 0.0, 595.0, 842.0))
            .parent(tree_id)
            .contents(content_id);
        page.resources().fonts().pair(Name(b"F1"), font_id);
        if with_form && i == 0 {
            page.annotations([field_id]);
        }
        page.finish();

        let mut content = Content::new();
        content
            .begin_text()
            .set_font(Name(b"F1"), 24.0)
            .next_line(72.0, 720.0)
            .show(Str(marker.as_bytes()))
            .end_text();
        pdf.stream(content_id, &content.finish());
    }

    if with_form {
        let mut field = pdf.form_field(field_id);
        field
            .partial_name(TextStr("name"))
            .field_type(FieldType::Text)
            .text_value(TextStr("Ada"));
        let mut widget = field.into_annotation();
        widget
            .rect(Rect::new(72.0, 600.0, 300.0, 630.0))
            .flags(AnnotationFlags::PRINT);
        widget.finish();
    }
    pdf.finish()
}

/// Runs qpdf on `pdf` with `args` before the file name and `after` behind it.
fn qpdf(pdf: &[u8], args: &[&str], after: &[&str]) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("in.pdf");
    std::fs::write(&path, pdf).unwrap();
    let program = qpdf_program();
    let output = Command::new(&program)
        .args(args)
        .arg(&path)
        .args(after)
        .output()
        .unwrap_or_else(|err| {
            panic!("could not run {program} (install qpdf or set QPDF_PATH): {err}")
        });
    assert!(
        output.status.success(),
        "qpdf {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn page_count(pdf: &[u8]) -> usize {
    String::from_utf8(qpdf(pdf, &["--show-npages"], &[]))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

fn assert_valid(pdf: &[u8]) {
    qpdf(pdf, &["--check"], &[]);
}

/// The PDF in qpdf's readable QDF form: streams uncompressed, pages in order.
fn qdf_text(pdf: &[u8]) -> String {
    let bytes = qpdf(pdf, &["--qdf", "--object-streams=disable"], &["-"]);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The page markers, in page order.
fn markers_in_order(pdf: &[u8], markers: &[&str]) -> Vec<String> {
    let text = qdf_text(pdf);
    let mut found: Vec<(usize, &str)> = markers
        .iter()
        .map(|marker| {
            let position = text
                .find(&format!("({marker})"))
                .unwrap_or_else(|| panic!("{marker} missing from the merged PDF"));
            (position, *marker)
        })
        .collect();
    found.sort();
    found
        .into_iter()
        .map(|(_, marker)| marker.to_owned())
        .collect()
}

/// `pdf` encrypted with AES-256; an empty user password means anyone can
/// open it and only the owner restrictions apply.
fn encrypted(pdf: &[u8], user_password: &str) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("locked.pdf");
    qpdf(
        pdf,
        &["--encrypt", user_password, "owner-secret", "256", "--"],
        &[out.to_str().unwrap()],
    );
    std::fs::read(out).unwrap()
}

#[tokio::test]
async fn merges_every_page_in_the_order_sent() {
    let harness = Harness::new();
    let a = pdf_with_pages(&["A1"]);
    let b = pdf_with_pages(&["B1", "B2"]);
    let c = pdf_with_pages(&["C1"]);

    let response = harness
        .merge(&[file("c.pdf", &c), file("a.pdf", &a), file("b.pdf", &b)])
        .await;

    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert_eq!(response.header(header::CONTENT_TYPE), "application/pdf");
    assert_eq!(
        response.header(header::CONTENT_DISPOSITION),
        "attachment; filename=\"nexa-merged.pdf\""
    );
    assert_eq!(response.header(header::CACHE_CONTROL), "no-store");
    assert_eq!(
        response.header(header::CONTENT_LENGTH),
        response.body.len().to_string()
    );
    let pdf = &response.body;
    assert_valid(pdf);
    assert_eq!(page_count(pdf), 4);
    assert_eq!(
        markers_in_order(pdf, &["A1", "B1", "B2", "C1"]),
        ["C1", "A1", "B1", "B2"]
    );
    harness.assert_no_leftovers();
}

#[tokio::test]
async fn keeps_form_fields() {
    let harness = Harness::new();
    let form = pdf_with_form(&["Form1"]);
    let plain = pdf_with_pages(&["Plain1"]);

    let response = harness
        .merge(&[file("form.pdf", &form), file("plain.pdf", &plain)])
        .await;

    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert_valid(&response.body);
    let text = qdf_text(&response.body);
    assert!(text.contains("/AcroForm"), "form dictionary dropped");
    assert!(text.contains("/T (name)"), "field dropped");
    assert!(text.contains("/V (Ada)"), "field value dropped");
    harness.assert_no_leftovers();
}

#[tokio::test]
async fn pdfs_with_only_an_owner_password_merge_into_an_open_pdf() {
    let harness = Harness::new();
    let restricted = encrypted(&pdf_with_pages(&["R1", "R2"]), "");
    let plain = pdf_with_pages(&["P1"]);

    let response = harness
        .merge(&[
            file("restricted.pdf", &restricted),
            file("plain.pdf", &plain),
        ])
        .await;

    assert_eq!(response.status, StatusCode::OK, "{}", response.text());
    assert_valid(&response.body);
    assert_eq!(page_count(&response.body), 3);
    let encryption = qpdf(&response.body, &["--show-encryption"], &[]);
    assert!(String::from_utf8_lossy(&encryption).contains("not encrypted"));
    harness.assert_no_leftovers();
}

#[tokio::test]
async fn a_pdf_that_needs_a_password_is_named_in_the_error() {
    let harness = Harness::new();
    let locked = encrypted(&pdf_with_pages(&["L1"]), "open-sesame");
    let plain = pdf_with_pages(&["P1"]);

    let response = harness
        .merge(&[
            file("plain.pdf", &plain),
            file("workshop handout.pdf", &locked),
        ])
        .await;

    assert_eq!(response.status, StatusCode::UNPROCESSABLE_ENTITY);
    let json = response.json();
    assert_eq!(json["code"], "pdf_encrypted");
    assert_eq!(
        json["error"],
        "File 2 (workshop handout.pdf) is protected with a password. Remove the password and try again."
    );
    harness.assert_no_leftovers();
}

#[tokio::test]
async fn a_broken_pdf_is_named_in_the_error() {
    let harness = Harness::new();
    let plain = pdf_with_pages(&["P1"]);

    let response = harness
        .merge(&[
            file("good.pdf", &plain),
            file("broken.pdf", b"%PDF-1.7\nthis is not really a PDF\n"),
            file("also-good.pdf", &plain),
        ])
        .await;

    assert_eq!(response.status, StatusCode::UNPROCESSABLE_ENTITY);
    let json = response.json();
    assert_eq!(json["code"], "pdf_invalid");
    assert_eq!(
        json["error"],
        "File 2 (broken.pdf) couldn't be read. It may be damaged or not a real PDF."
    );
    harness.assert_no_leftovers();
}

#[tokio::test]
async fn an_image_named_like_a_pdf_is_refused_before_merging() {
    let harness = Harness::new();
    let plain = pdf_with_pages(&["P1"]);

    let response = harness
        .merge(&[
            file("plain.pdf", &plain),
            file("photo.pdf", b"\x89PNG\r\n\x1a\nnot really"),
        ])
        .await;

    assert_eq!(response.status, StatusCode::UNSUPPORTED_MEDIA_TYPE);
    let json = response.json();
    assert_eq!(json["code"], "unsupported_file_type");
    assert_eq!(json["error"], "File 2 (photo.pdf) isn't a PDF.");
    harness.assert_no_leftovers();
}

#[tokio::test]
async fn one_file_is_not_enough() {
    let harness = Harness::new();

    let response = harness
        .merge(&[file("only.pdf", &pdf_with_pages(&["O1"]))])
        .await;

    assert_eq!(response.status, StatusCode::BAD_REQUEST);
    assert_eq!(response.json()["code"], "not_enough_files");
    harness.assert_no_leftovers();
}

#[tokio::test]
async fn a_missing_qpdf_is_an_internal_error() {
    let harness = Harness::with(&[("QPDF_PATH", "/nonexistent/qpdf")]);
    let plain = pdf_with_pages(&["P1"]);

    let response = harness
        .merge(&[file("a.pdf", &plain), file("b.pdf", &plain)])
        .await;

    assert_eq!(response.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(response.json()["code"], "internal");
    harness.assert_no_leftovers();
}

#[tokio::test]
async fn a_merge_that_runs_too_long_is_stopped() {
    // A stand-in for qpdf that never finishes.
    let bin = tempfile::tempdir().unwrap();
    let slow = bin.path().join("slow-qpdf");
    std::fs::write(
        &slow,
        "#!/bin/sh\n[ \"$1\" = --version ] && exit 0\nexec sleep 30\n",
    )
    .unwrap();
    make_executable(&slow);
    wait_until_runnable(&slow);
    let harness = Harness::with(&[
        ("QPDF_PATH", slow.to_str().unwrap()),
        ("JOB_TIMEOUT_SECS", "1"),
    ]);
    let plain = pdf_with_pages(&["P1"]);

    let started = std::time::Instant::now();
    let response = harness
        .merge(&[file("a.pdf", &plain), file("b.pdf", &plain)])
        .await;

    assert_eq!(response.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.json()["code"], "processing_timeout");
    assert!(
        started.elapsed().as_secs() < 10,
        "the slow job wasn't cut off"
    );
    harness.assert_no_leftovers();
}

/// A freshly written program can't run while another thread's child process
/// still holds the write handle it inherited ("text file busy"). That clears
/// as soon as that child starts its own program.
fn wait_until_runnable(program: &Path) {
    for _ in 0..100 {
        if Command::new(program).arg("--version").status().is_ok() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("{} never became runnable", program.display());
}

#[cfg(unix)]
fn make_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}
