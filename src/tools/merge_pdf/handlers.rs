use std::{path::PathBuf, time::Instant};

use anyhow::Context;
use axum::{
    extract::{Request, State},
    http::StatusCode,
    response::Response,
};

use crate::{
    error::{AppError, AppResult},
    jobs::pdf_file_response,
    qpdf::{self, MergeError},
    state::AppState,
    upload::{self, FileKind, Upload, UploadRules},
};

const RULES: UploadRules = UploadRules {
    accept: &[FileKind::Pdf],
    what: "a PDF",
    min_files: 2,
};

const OUTPUT_FILENAME: &str = "nexa-merged.pdf";

/// `POST /api/pdf/merge`: multipart, field `files` repeated in order.
pub async fn merge(State(state): State<AppState>, request: Request) -> AppResult<Response> {
    let started = Instant::now();
    let upload = upload::spool(&state, request, &RULES).await?;
    let upload_ms = started.elapsed().as_millis() as u64;
    let input_bytes: u64 = upload.files.iter().map(|f| f.size).sum();
    let inputs: Vec<PathBuf> = upload.files.iter().map(|f| f.path.clone()).collect();
    let output = upload.dir().join("out.pdf");

    let merging = Instant::now();
    state
        .jobs
        .run(async {
            qpdf::merge(&state.config.qpdf_path, &inputs, &output)
                .await
                .map_err(|err| merge_error(err, &upload))
        })
        .await?;
    let merge_ms = merging.elapsed().as_millis() as u64;

    // Open the result, then delete the directory: the open handle keeps the
    // file readable while it streams, and nothing is left on disk afterwards.
    let file = tokio::fs::File::open(&output)
        .await
        .context("could not open the merged PDF")?;
    let len = file
        .metadata()
        .await
        .context("could not read the merged PDF's size")?
        .len();
    let files = upload.files.len();
    drop(upload);

    tracing::info!(
        files,
        input_bytes,
        output_bytes = len,
        upload_ms,
        merge_ms,
        "PDFs merged"
    );
    Ok(pdf_file_response(file, len, OUTPUT_FILENAME))
}

fn merge_error(err: MergeError, upload: &Upload) -> AppError {
    let file = |index: Option<usize>| match index {
        Some(index) => upload.describe(index),
        None => "One of the files".to_owned(),
    };
    match err {
        MergeError::Encrypted { index } => AppError::client(
            StatusCode::UNPROCESSABLE_ENTITY,
            "pdf_encrypted",
            format!(
                "{} is protected with a password. Remove the password and try again.",
                file(index)
            ),
        ),
        MergeError::Invalid { index } => AppError::client(
            StatusCode::UNPROCESSABLE_ENTITY,
            "pdf_invalid",
            format!(
                "{} couldn't be read. It may be damaged or not a real PDF.",
                file(index)
            ),
        ),
        MergeError::Other(err) => AppError::Internal(err),
    }
}
