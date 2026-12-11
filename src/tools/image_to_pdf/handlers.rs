use std::time::Instant;

use axum::{
    extract::{Request, State},
    http::StatusCode,
    response::Response,
};

use super::convert::{self, ConvertError, ImagePdfOptions, SourceFormat, SourceImage};
use crate::{
    error::{AppError, AppResult},
    jobs::pdf_response,
    state::AppState,
    upload::{self, FileKind, UploadRules},
};

const RULES: UploadRules = UploadRules {
    accept: &[FileKind::Jpeg, FileKind::Png],
    what: "a JPG or PNG image",
    min_files: 1,
};

const OUTPUT_FILENAME: &str = "nexa-images.pdf";

/// `POST /api/pdf/from-images`: multipart, field `files` repeated in order.
pub async fn from_images(State(state): State<AppState>, request: Request) -> AppResult<Response> {
    let started = Instant::now();
    let upload = upload::spool(&state, request, &RULES).await?;
    let upload_ms = started.elapsed().as_millis() as u64;
    let names: Vec<Option<String>> = upload.files.iter().map(|f| f.name.clone()).collect();
    let input_bytes: u64 = upload.files.iter().map(|f| f.size).sum();
    let sources: Vec<SourceImage> = upload
        .files
        .iter()
        .map(|file| SourceImage {
            path: file.path.clone(),
            format: match file.kind {
                FileKind::Jpeg => SourceFormat::Jpeg,
                // `RULES` only lets JPEG and PNG through.
                _ => SourceFormat::Png,
            },
        })
        .collect();
    let max_pixels = state.config.max_image_pixels;

    let converting = Instant::now();
    // The upload moves into the job so its files outlive a timed-out request
    // until the conversion really stops.
    let result = state
        .jobs
        .run_blocking(move || {
            let pdf = convert::images_to_pdf(&sources, &ImagePdfOptions::default(), max_pixels);
            drop(upload);
            pdf
        })
        .await?;
    let pdf = result.map_err(|err| convert_error(err, &names, max_pixels))?;
    let convert_ms = converting.elapsed().as_millis() as u64;

    tracing::info!(
        files = names.len(),
        input_bytes,
        output_bytes = pdf.len(),
        upload_ms,
        convert_ms,
        "images converted to PDF"
    );
    Ok(pdf_response(pdf, OUTPUT_FILENAME))
}

fn describe(index: usize, names: &[Option<String>]) -> String {
    match names.get(index).and_then(Option::as_deref) {
        Some(name) => format!("File {} ({name})", index + 1),
        None => format!("File {}", index + 1),
    }
}

fn convert_error(err: ConvertError, names: &[Option<String>], max_pixels: u64) -> AppError {
    match err {
        ConvertError::Unreadable { index } => AppError::client(
            StatusCode::UNPROCESSABLE_ENTITY,
            "image_unreadable",
            format!(
                "{} couldn't be read. It may be damaged or not a real image.",
                describe(index, names)
            ),
        ),
        ConvertError::TooLarge { index, size } => {
            let limit = max_pixels / 1_000_000;
            let size = size
                .map(|(w, h)| format!(" is {w} × {h} pixels, which"))
                .unwrap_or_default();
            AppError::client(
                StatusCode::UNPROCESSABLE_ENTITY,
                "image_too_large",
                format!(
                    "{}{size} is more than the {limit} megapixel limit.",
                    describe(index, names)
                ),
            )
        }
        ConvertError::Other(err) => AppError::Internal(err),
    }
}
