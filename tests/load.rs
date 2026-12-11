//! Load sanity: many uploads at once must queue or get `503 busy`, never
//! run past the concurrency cap, and never leave files behind.
//!
//! Processing is a stand-in for qpdf that takes about a second per job, so
//! the timing is predictable without large files. Memory under real load was
//! measured in production (see the project docs).

mod common;

use std::time::{Duration, Instant};

use axum::{Router, http::StatusCode};
use common::{Part, fake_program, file, lazy_pool, post_multipart, send, test_config_with};
use nexa_backend::{build_app, state::AppState};
use tempfile::TempDir;

const ROUTE: &str = "/api/pdf/merge";

/// Takes a second, then "merges" by copying the first input to the output
/// (the last argument).
const ONE_SECOND_MERGE: &str = r#"first="$4"
for last; do :; done
sleep 1
cp "$first" "$last""#;

struct Harness {
    app: Router,
    temp_root: TempDir,
    _program_dir: TempDir,
}

impl Harness {
    fn new(queue_wait_secs: &str) -> Self {
        let (program_dir, program) = fake_program("slow-qpdf", ONE_SECOND_MERGE);
        let temp_root = tempfile::tempdir().unwrap();
        let config = test_config_with(&[
            ("TEMP_DIR", temp_root.path().to_str().unwrap()),
            ("RATE_LIMIT_UPLOADS_BURST", "100"),
            ("QPDF_PATH", program.to_str().unwrap()),
            ("MAX_CONCURRENT_JOBS", "1"),
            ("JOB_QUEUE_WAIT_SECS", queue_wait_secs),
        ]);
        let state = AppState::new(config.clone(), lazy_pool(&config));
        Self {
            app: build_app(state),
            temp_root,
            _program_dir: program_dir,
        }
    }

    /// Sends `count` merges at the same time; returns each status code.
    async fn merge_at_once(&self, count: usize) -> Vec<(StatusCode, String)> {
        let pdf = b"%PDF-1.7\n% stand-in\n".to_vec();
        let tasks: Vec<_> = (0..count)
            .map(|i| {
                let app = self.app.clone();
                let parts: Vec<Part> = vec![
                    file(&format!("a{i}.pdf"), &pdf),
                    file(&format!("b{i}.pdf"), &pdf),
                ];
                tokio::spawn(async move {
                    let response = send(app, post_multipart(ROUTE, &parts)).await;
                    let code = if response.status == StatusCode::OK {
                        String::new()
                    } else {
                        response.json()["code"].as_str().unwrap().to_owned()
                    };
                    (response.status, code)
                })
            })
            .collect();
        let mut results = Vec::new();
        for task in tasks {
            results.push(task.await.unwrap());
        }
        results
    }

    fn assert_no_leftovers(&self) {
        let left = std::fs::read_dir(self.temp_root.path()).unwrap().count();
        assert_eq!(left, 0, "temp files left behind");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jobs_beyond_the_cap_are_turned_away_as_busy() {
    let harness = Harness::new("0");

    let results = harness.merge_at_once(6).await;

    let ok = results.iter().filter(|(s, _)| *s == StatusCode::OK).count();
    let busy = results
        .iter()
        .filter(|(s, code)| *s == StatusCode::SERVICE_UNAVAILABLE && code == "busy")
        .count();
    assert!(ok >= 1, "nothing was processed: {results:?}");
    assert!(busy >= 1, "nobody was turned away: {results:?}");
    assert_eq!(ok + busy, 6, "unexpected answers: {results:?}");
    harness.assert_no_leftovers();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queued_jobs_wait_and_run_one_at_a_time() {
    let harness = Harness::new("10");

    let started = Instant::now();
    let results = harness.merge_at_once(3).await;
    let elapsed = started.elapsed();

    assert!(
        results.iter().all(|(s, _)| *s == StatusCode::OK),
        "{results:?}"
    );
    // One slot: three one-second jobs take at least three seconds in total.
    assert!(
        elapsed >= Duration::from_millis(2900),
        "jobs overlapped: {elapsed:?}"
    );
    harness.assert_no_leftovers();
}
