//! Shared helpers for file-processing jobs: a concurrency cap with a bounded
//! queue, timeouts, PDF responses and cleanup of leftover temp directories.
//!
//! The cap is what keeps the server from running out of memory: every job
//! (an image conversion, a qpdf run) holds a permit while it works, and
//! requests that can't get one within `queue_wait` get `503 busy`.

use std::{
    fs,
    future::Future,
    io,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime},
};

use anyhow::anyhow;
use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::io::ReaderStream;

use crate::{
    config::JobLimits,
    error::{AppError, AppResult},
};

/// Prefix of every per-request temp directory; the startup sweep only
/// touches directories with this prefix.
pub const TEMP_DIR_PREFIX: &str = "nexa-";

#[derive(Debug, Clone)]
pub struct Jobs {
    permits: Arc<Semaphore>,
    limits: JobLimits,
}

impl Jobs {
    pub fn new(limits: JobLimits) -> Self {
        Self {
            permits: Arc::new(Semaphore::new(limits.max_concurrent.get())),
            limits,
        }
    }

    /// Waits up to `queue_wait` for a free slot.
    pub async fn acquire(&self) -> AppResult<OwnedSemaphorePermit> {
        let permit = tokio::time::timeout(
            self.limits.queue_wait,
            Arc::clone(&self.permits).acquire_owned(),
        )
        .await;
        match permit {
            Ok(Ok(permit)) => Ok(permit),
            Ok(Err(closed)) => Err(anyhow!("job semaphore closed: {closed}").into()),
            Err(_) => Err(busy()),
        }
    }

    /// Runs CPU-heavy work on the blocking thread pool, holding a permit.
    ///
    /// A blocking task can't be cancelled: after a timeout it keeps running
    /// until it finishes. The permit moves into the task, so it is released
    /// only then, and the concurrency cap stays truthful.
    pub async fn run_blocking<T, F>(&self, work: F) -> AppResult<T>
    where
        T: Send + 'static,
        F: FnOnce() -> T + Send + 'static,
    {
        let permit = self.acquire().await?;
        let task = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            work()
        });
        match tokio::time::timeout(self.limits.timeout, task).await {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(join_error)) => Err(anyhow!("processing task failed: {join_error}").into()),
            Err(_) => Err(timed_out()),
        }
    }

    /// Runs async work (e.g. waiting for a child process) holding a permit.
    /// On timeout the future is dropped, so a process spawned with
    /// `kill_on_drop(true)` is killed and the permit is released.
    pub async fn run<T, F>(&self, work: F) -> AppResult<T>
    where
        F: Future<Output = AppResult<T>>,
    {
        let _permit = self.acquire().await?;
        tokio::time::timeout(self.limits.timeout, work)
            .await
            .unwrap_or_else(|_| Err(timed_out()))
    }
}

fn busy() -> AppError {
    AppError::client(
        StatusCode::SERVICE_UNAVAILABLE,
        "busy",
        "The server is busy right now. Please try again in a moment.",
    )
}

fn timed_out() -> AppError {
    AppError::client(
        StatusCode::SERVICE_UNAVAILABLE,
        "processing_timeout",
        "Processing took too long. Try fewer or smaller files.",
    )
}

/// Headers shared by every PDF download. `filename` must be plain ASCII
/// without quotes; it is chosen by the server, never by the client.
fn pdf_headers(filename: &str) -> [(header::HeaderName, HeaderValue); 3] {
    debug_assert!(
        filename
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
    );
    let disposition = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\""))
        .expect("server-chosen filename is a valid header value");
    [
        (
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/pdf"),
        ),
        (header::CONTENT_DISPOSITION, disposition),
        // Outputs contain people's documents: never let caches keep them.
        (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
    ]
}

/// A PDF download from memory.
pub fn pdf_response(bytes: Vec<u8>, filename: &str) -> Response {
    (StatusCode::OK, pdf_headers(filename), bytes).into_response()
}

/// A PDF download streamed from an open file, so large outputs never sit in
/// memory. Open the file, then drop the request's temp directory: on Linux the
/// open handle stays readable after the directory is deleted.
pub fn pdf_file_response(file: tokio::fs::File, len: u64, filename: &str) -> Response {
    let mut response = (
        StatusCode::OK,
        pdf_headers(filename),
        Body::from_stream(ReaderStream::new(file)),
    )
        .into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    response
}

/// Deletes `nexa-*` directories in `root` that were last modified more than
/// `older_than` ago: leftovers from a crash, since normal requests clean up
/// after themselves. Returns how many were removed.
pub fn sweep_temp_dir(root: &Path, older_than: Duration) -> io::Result<usize> {
    let now = SystemTime::now();
    let mut removed = 0;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let is_ours = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(TEMP_DIR_PREFIX));
        let metadata = entry.metadata()?;
        if !is_ours || !metadata.is_dir() {
            continue;
        }
        let age = metadata
            .modified()
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .unwrap_or_default();
        if age >= older_than {
            match fs::remove_dir_all(entry.path()) {
                Ok(()) => removed += 1,
                // Another process may be removing it at the same time.
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use http_body_util::BodyExt;

    use super::*;

    fn jobs(max: usize, queue_wait_ms: u64, timeout_ms: u64) -> Jobs {
        Jobs::new(JobLimits {
            max_concurrent: NonZeroUsize::new(max).unwrap(),
            queue_wait: Duration::from_millis(queue_wait_ms),
            timeout: Duration::from_millis(timeout_ms),
        })
    }

    fn code(err: AppError) -> &'static str {
        match err {
            AppError::Client { code, .. } => code,
            AppError::Internal(err) => panic!("expected a client error, got {err:?}"),
        }
    }

    #[tokio::test]
    async fn runs_blocking_work() {
        assert_eq!(
            jobs(1, 100, 1000).run_blocking(|| 21 * 2).await.unwrap(),
            42
        );
    }

    #[tokio::test]
    async fn answers_busy_when_no_slot_frees_up_in_time() {
        let jobs = jobs(1, 50, 1000);
        let _held = jobs.acquire().await.unwrap();
        let err = jobs.run_blocking(|| ()).await.unwrap_err();
        assert_eq!(code(err), "busy");
    }

    #[tokio::test]
    async fn waits_in_the_queue_for_a_slot() {
        let jobs = jobs(1, 2000, 1000);
        let held = jobs.acquire().await.unwrap();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            drop(held);
        });
        assert_eq!(jobs.run_blocking(|| "ran").await.unwrap(), "ran");
    }

    #[tokio::test]
    async fn timed_out_blocking_work_keeps_its_slot_until_it_finishes() {
        let jobs = jobs(1, 0, 50);
        let (finished_tx, finished_rx) = std::sync::mpsc::channel();
        let err = jobs
            .run_blocking(move || {
                std::thread::sleep(Duration::from_millis(300));
                finished_tx.send(()).unwrap();
            })
            .await
            .unwrap_err();
        assert_eq!(code(err), "processing_timeout");

        // Still running, so the only slot is still taken.
        assert_eq!(code(jobs.acquire().await.unwrap_err()), "busy");

        tokio::task::spawn_blocking(move || finished_rx.recv().unwrap())
            .await
            .unwrap();
        // The task releases the slot right after it returns.
        let mut freed = false;
        for _ in 0..100 {
            if jobs.acquire().await.is_ok() {
                freed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(freed, "slot was never released");
    }

    #[tokio::test]
    async fn a_panicking_job_is_an_internal_error_and_frees_its_slot() {
        let jobs = jobs(1, 100, 1000);
        let err = jobs
            .run_blocking::<(), _>(|| panic!("boom"))
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Internal(_)));
        assert!(jobs.acquire().await.is_ok());
    }

    #[tokio::test]
    async fn async_work_is_dropped_on_timeout_and_frees_its_slot() {
        let jobs = jobs(1, 0, 50);
        let err = jobs
            .run(async {
                tokio::time::sleep(Duration::from_secs(10)).await;
                Ok(())
            })
            .await
            .unwrap_err();
        assert_eq!(code(err), "processing_timeout");
        assert!(jobs.acquire().await.is_ok());
    }

    #[tokio::test]
    async fn pdf_responses_are_downloads_that_are_never_cached() {
        let response = pdf_response(b"%PDF-1.7".to_vec(), "nexa-merged.pdf");
        assert_eq!(response.status(), StatusCode::OK);
        let headers = response.headers();
        assert_eq!(headers[header::CONTENT_TYPE], "application/pdf");
        assert_eq!(
            headers[header::CONTENT_DISPOSITION],
            "attachment; filename=\"nexa-merged.pdf\""
        );
        assert_eq!(headers[header::CACHE_CONTROL], "no-store");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], b"%PDF-1.7");
    }

    #[tokio::test]
    async fn file_responses_stream_after_the_directory_is_gone() {
        let dir = tempfile::Builder::new()
            .prefix(TEMP_DIR_PREFIX)
            .tempdir()
            .unwrap();
        let path = dir.path().join("out.pdf");
        fs::write(&path, b"%PDF-1.7 streamed").unwrap();
        let file = tokio::fs::File::open(&path).await.unwrap();
        let len = file.metadata().await.unwrap().len();
        drop(dir);
        assert!(!path.exists());

        let response = pdf_file_response(file, len, "nexa-merged.pdf");
        assert_eq!(response.headers()[header::CONTENT_LENGTH], "17");
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], b"%PDF-1.7 streamed");
    }

    #[test]
    fn sweep_removes_only_old_nexa_directories() {
        let root = tempfile::tempdir().unwrap();
        let ours = root.path().join("nexa-leftover");
        fs::create_dir(&ours).unwrap();
        fs::write(ours.join("000.bin"), b"data").unwrap();
        let other_dir = root.path().join("someone-else");
        fs::create_dir(&other_dir).unwrap();
        let our_named_file = root.path().join("nexa-file.txt");
        fs::write(&our_named_file, b"not a directory").unwrap();

        // Fresh directories are kept: they may belong to a running request.
        assert_eq!(
            sweep_temp_dir(root.path(), Duration::from_secs(3600)).unwrap(),
            0
        );
        assert!(ours.exists());

        assert_eq!(sweep_temp_dir(root.path(), Duration::ZERO).unwrap(), 1);
        assert!(!ours.exists());
        assert!(other_dir.exists());
        assert!(our_named_file.exists());
    }
}
