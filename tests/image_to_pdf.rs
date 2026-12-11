//! `POST /api/pdf/from-images` through the full app. No database needed.
//!
//! Generated PDFs are checked with qpdf (`QPDF_PATH`, default `qpdf`), the
//! same tool the merge feature uses. CI installs it; locally:
//! `sudo apt install qpdf`.

mod common;

use std::{io::Cursor, process::Command};

use axum::{
    Router,
    http::{StatusCode, header},
};
use common::{Part, TestResponse, file, lazy_pool, post_multipart, send, test_config_with};
use image::{DynamicImage, ImageBuffer, ImageFormat, Luma, Rgb, RgbImage, Rgba};
use nexa_backend::{build_app, state::AppState};
use tempfile::TempDir;

const ROUTE: &str = "/api/pdf/from-images";

struct Harness {
    app: Router,
    temp_root: TempDir,
}

impl Harness {
    fn new() -> Self {
        let temp_root = tempfile::tempdir().unwrap();
        let config = test_config_with(&[
            ("TEMP_DIR", temp_root.path().to_str().unwrap()),
            ("RATE_LIMIT_UPLOADS_BURST", "100"),
        ]);
        let state = AppState::new(config.clone(), lazy_pool(&config));
        Self {
            app: build_app(state),
            temp_root,
        }
    }

    async fn convert(&self, parts: &[Part]) -> TestResponse {
        send(self.app.clone(), post_multipart(ROUTE, parts)).await
    }

    fn assert_no_leftovers(&self) {
        let left = std::fs::read_dir(self.temp_root.path()).unwrap().count();
        assert_eq!(left, 0, "temp files left behind");
    }
}

fn encode(image: &DynamicImage, format: ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    image.write_to(&mut out, format).unwrap();
    out.into_inner()
}

/// A 40 × 20 JPEG tagged "rotate 90° clockwise to display" (EXIF orientation 6),
/// as phones save portrait photos.
fn rotated_phone_jpeg() -> Vec<u8> {
    let mut exif = b"MM\0\x2a\0\0\0\x08\0\x01".to_vec();
    exif.extend_from_slice(&[0x01, 0x12, 0x00, 0x03, 0, 0, 0, 1, 0, 6, 0, 0, 0, 0, 0, 0]);
    let mut out = Vec::new();
    let mut encoder = jpeg_encoder::Encoder::new(&mut out, 90);
    encoder.add_exif_metadata(&exif).unwrap();
    encoder
        .encode(
            &vec![180_u8; 40 * 20 * 3],
            40,
            20,
            jpeg_encoder::ColorType::Rgb,
        )
        .unwrap();
    out
}

/// A photo-like JPEG with noise, so compression behaves like a real photo.
fn noisy_jpeg(width: u32, height: u32) -> Vec<u8> {
    let mut seed = 0x2545_f491_u32;
    let image = RgbImage::from_fn(width, height, |x, y| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        let noise = (seed % 40) as u8;
        Rgb([
            (x % 200) as u8 + noise,
            (y % 200) as u8 + noise,
            120 + noise,
        ])
    });
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 85)
        .encode_image(&image)
        .unwrap();
    out
}

/// A tiny PNG whose header claims `width × height` pixels.
fn png_claiming(width: u32, height: u32) -> Vec<u8> {
    fn crc32(bytes: &[u8]) -> u32 {
        let mut crc = !0_u32;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&u32::try_from(data.len()).unwrap().to_be_bytes());
        let mut typed = kind.to_vec();
        typed.extend_from_slice(data);
        out.extend_from_slice(&typed);
        out.extend_from_slice(&crc32(&typed).to_be_bytes());
    }
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 0, 0, 0, 0]); // 8-bit grayscale
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(
        &mut png,
        b"IDAT",
        &[0x78, 0x9C, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01],
    );
    chunk(&mut png, b"IEND", &[]);
    png
}

fn qpdf(pdf: &[u8], args: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("out.pdf");
    std::fs::write(&path, pdf).unwrap();
    let program = std::env::var("QPDF_PATH").unwrap_or_else(|_| "qpdf".to_owned());
    let output = Command::new(&program)
        .args(args)
        .arg(&path)
        .output()
        .unwrap_or_else(|err| {
            panic!("could not run {program} (install qpdf or set QPDF_PATH): {err}")
        });
    assert!(
        output.status.success(),
        "qpdf {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// `[width, height]` of each page, from the PDF text.
fn media_boxes(pdf: &[u8]) -> Vec<(f32, f32)> {
    let text = String::from_utf8_lossy(pdf);
    text.match_indices("/MediaBox [")
        .map(|(start, marker)| {
            let rest = &text[start + marker.len()..];
            let numbers: Vec<f32> = rest[..rest.find(']').unwrap()]
                .split_whitespace()
                .map(|n| n.parse().unwrap())
                .collect();
            (numbers[2], numbers[3])
        })
        .collect()
}

fn assert_error(res: &TestResponse, status: StatusCode, code: &str) {
    assert_eq!(res.status, status, "{}", String::from_utf8_lossy(&res.body));
    assert_eq!(res.json()["code"], code);
}

#[tokio::test]
async fn converts_images_in_order_into_a_valid_pdf() {
    let h = Harness::new();
    let mut transparent = ImageBuffer::from_pixel(30, 30, Rgba([0_u8, 0, 0, 0]));
    transparent.put_pixel(0, 0, Rgba([255, 0, 0, 255]));
    let gray = DynamicImage::ImageLuma8(ImageBuffer::from_pixel(60, 20, Luma([90_u8])));
    let deep = DynamicImage::ImageRgb16(ImageBuffer::from_pixel(20, 20, Rgb([1_u16, 2, 3])));

    let res = h
        .convert(&[
            file("portrait.jpg", &rotated_phone_jpeg()),
            file(
                "logo.png",
                &encode(&DynamicImage::ImageRgba8(transparent), ImageFormat::Png),
            ),
            file("scan.png", &encode(&gray, ImageFormat::Png)),
            file("deep.png", &encode(&deep, ImageFormat::Png)),
        ])
        .await;

    assert_eq!(
        res.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&res.body)
    );
    assert_eq!(res.header(header::CONTENT_TYPE), "application/pdf");
    assert_eq!(
        res.header(header::CONTENT_DISPOSITION),
        "attachment; filename=\"nexa-images.pdf\""
    );
    assert_eq!(res.header(header::CACHE_CONTROL), "no-store");

    let pdf = &res.body;
    qpdf(pdf, &["--check"]);
    assert_eq!(qpdf(pdf, &["--show-npages"]).trim(), "4");

    let pages = media_boxes(pdf);
    assert_eq!(pages.len(), 4);
    assert!(
        pages.iter().all(|(w, _)| *w == 595.0),
        "A4 width: {pages:?}"
    );
    assert!(
        pages[0].1 > pages[0].0,
        "rotated photo is portrait: {pages:?}"
    );
    assert_eq!(pages[1], (595.0, 595.0), "square logo");
    assert!(pages[2].1 < pages[2].0, "wide scan is landscape");
    h.assert_no_leftovers();
}

#[tokio::test]
async fn keeps_photo_pdfs_about_as_small_as_the_photos() {
    let h = Harness::new();
    let photos: Vec<Vec<u8>> = (0..3).map(|_| noisy_jpeg(1200, 900)).collect();
    let input: usize = photos.iter().map(Vec::len).sum();
    let parts: Vec<Part> = photos
        .iter()
        .enumerate()
        .map(|(i, bytes)| file(&format!("IMG_{i}.jpg"), bytes))
        .collect();

    let res = h.convert(&parts).await;
    assert_eq!(res.status, StatusCode::OK);
    let output = res.body.len();
    // Re-encoded at quality 90, so a bit larger than quality-85 inputs, but
    // nowhere near the 5–10× of embedding raw pixels.
    assert!(output < input * 2, "output {output} B vs input {input} B");
}

#[tokio::test]
async fn refuses_decompression_bombs_before_decoding() {
    let h = Harness::new();
    let res = h
        .convert(&[
            file(
                "ok.png",
                &encode(
                    &DynamicImage::ImageLuma8(ImageBuffer::from_pixel(10, 10, Luma([0_u8]))),
                    ImageFormat::Png,
                ),
            ),
            file("bomb.png", &png_claiming(20_000, 20_000)),
        ])
        .await;
    assert_error(&res, StatusCode::UNPROCESSABLE_ENTITY, "image_too_large");
    assert_eq!(
        res.json()["error"],
        "File 2 (bomb.png) is 20000 × 20000 pixels, which is more than the 50 megapixel limit."
    );
    h.assert_no_leftovers();
}

#[tokio::test]
async fn names_the_damaged_image() {
    let h = Harness::new();
    let jpeg = rotated_phone_jpeg();
    let res = h
        .convert(&[
            file("fine.jpg", &jpeg),
            file("cut-off.jpg", &jpeg[..jpeg.len() / 2]),
        ])
        .await;
    assert_error(&res, StatusCode::UNPROCESSABLE_ENTITY, "image_unreadable");
    assert_eq!(
        res.json()["error"],
        "File 2 (cut-off.jpg) couldn't be read. It may be damaged or not a real image."
    );
    h.assert_no_leftovers();
}

#[tokio::test]
async fn refuses_files_that_are_not_jpg_or_png() {
    let h = Harness::new();
    let res = h
        .convert(&[file("photo.jpg", b"this is a text file")])
        .await;
    assert_error(
        &res,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "unsupported_file_type",
    );
    assert_eq!(
        res.json()["error"],
        "File 1 (photo.jpg) isn't a JPG or PNG image."
    );

    let res = h.convert(&[file("doc.png", b"%PDF-1.7\n")]).await;
    assert_error(
        &res,
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "unsupported_file_type",
    );
    h.assert_no_leftovers();
}

#[tokio::test]
async fn refuses_more_than_20_files() {
    let h = Harness::new();
    let png = png_claiming(2, 2);
    let parts: Vec<Part> = (1..=21).map(|i| file(&format!("{i}.png"), &png)).collect();
    let res = h.convert(&parts).await;
    assert_error(&res, StatusCode::PAYLOAD_TOO_LARGE, "too_many_files");
    h.assert_no_leftovers();
}

#[tokio::test]
async fn needs_at_least_one_image() {
    let h = Harness::new();
    let res = h.convert(&[]).await;
    assert_error(&res, StatusCode::BAD_REQUEST, "no_files");
}

/// Twenty 12-megapixel phone photos, the "Done when" target. Skipped by
/// default; run with:
/// `cargo test --release --test image_to_pdf -- --ignored --nocapture`
#[tokio::test]
#[ignore = "benchmark; run explicitly in release mode"]
async fn benchmark_twenty_phone_photos() {
    let temp_root = tempfile::tempdir().unwrap();
    let config = test_config_with(&[
        ("TEMP_DIR", temp_root.path().to_str().unwrap()),
        ("MAX_FILE_SIZE_MB", "20"),
        ("MAX_REQUEST_SIZE_MB", "200"),
    ]);
    let app = build_app(AppState::new(config.clone(), lazy_pool(&config)));
    let photo = noisy_jpeg(4000, 3000);
    let parts: Vec<Part> = (0..20)
        .map(|i| file(&format!("IMG_{i:04}.jpg"), &photo))
        .collect();

    let started = std::time::Instant::now();
    let res = send(app, post_multipart(ROUTE, &parts)).await;
    let elapsed = started.elapsed();
    assert_eq!(res.status, StatusCode::OK);
    println!(
        "20 × {} KB photos → {} KB PDF in {:.1} s",
        photo.len() / 1024,
        res.body.len() / 1024,
        elapsed.as_secs_f64()
    );
}
