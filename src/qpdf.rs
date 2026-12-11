//! Structural PDF work with the qpdf command-line tool.
//!
//! qpdf runs as a separate process: a malicious or broken PDF can't crash the
//! server, and a job that runs too long is killed (the child is spawned with
//! `kill_on_drop`, so dropping the future on timeout ends it). Arguments are
//! passed one by one, never through a shell, and every path is one the server
//! generated.

use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, anyhow, bail};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};

/// How much of qpdf's error output is kept for classifying and logging.
const MAX_STDERR_BYTES: u64 = 16 * 1024;

/// `qpdf --version` should answer immediately.
const VERSION_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a merge failed. `index` is the position of the input qpdf complained
/// about, when its message names one.
#[derive(Debug, thiserror::Error)]
pub enum MergeError {
    #[error("input needs a password")]
    Encrypted { index: Option<usize> },
    #[error("input is not a readable PDF")]
    Invalid { index: Option<usize> },
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// Checks that `program` is a working qpdf and returns its version line,
/// e.g. `qpdf version 11.9.0`. Run at startup so a missing binary fails the
/// deploy instead of the first merge.
pub async fn version(program: &Path) -> anyhow::Result<String> {
    let output = tokio::time::timeout(
        VERSION_TIMEOUT,
        Command::new(program)
            .arg("--version")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| anyhow!("qpdf at QPDF_PATH ({}) did not answer", program.display()))?
    .with_context(|| format!("qpdf not found at QPDF_PATH ({})", program.display()))?;
    if !output.status.success() {
        bail!(
            "qpdf at QPDF_PATH ({}) failed: {}",
            program.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout.lines().next().unwrap_or_default().trim().to_owned())
}

/// Writes every page of `inputs`, in order, into a new PDF at `output`.
///
/// Damaged files are repaired where qpdf can (its warnings don't fail the
/// merge). Files with only an owner password (printing or copying
/// restrictions) merge fine; files that need a password to open don't. The
/// caller enforces the time limit by dropping this future.
pub async fn merge(program: &Path, inputs: &[PathBuf], output: &Path) -> Result<(), MergeError> {
    let mut command = Command::new(program);
    command
        // Exit code 3 means "succeeded with warnings": treat it as success.
        .arg("--warning-exit-0")
        .arg("--empty")
        .arg("--pages");
    // Every file gets an explicit range ("1-z" = all pages). Without one,
    // qpdf has to guess whether the next argument is a range or another file,
    // and qpdf 12 guesses wrong for our paths.
    for input in inputs {
        command.arg(input).arg("1-z");
    }
    let mut child = command
        .arg("--")
        .arg(output)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("could not start qpdf ({})", program.display()))?;
    let stderr = child.stderr.take().expect("stderr is piped");
    let (status, stderr) = tokio::join!(child.wait(), read_capped(stderr));
    let status = status.context("could not wait for qpdf")?;
    let stderr = stderr.context("could not read qpdf's output")?;

    match status.code() {
        Some(0) => {
            if !stderr.is_empty() {
                tracing::debug!(%stderr, "qpdf repaired or warned about an input");
            }
            Ok(())
        }
        // 2 = qpdf couldn't do the job because of an input.
        Some(2) => {
            tracing::info!(%stderr, "qpdf refused an input");
            Err(classify(&stderr, inputs))
        }
        _ => Err(MergeError::Other(anyhow!(
            "qpdf ended unexpectedly ({status}): {stderr}"
        ))),
    }
}

/// Keeps the first `MAX_STDERR_BYTES` and drains the rest, so a flood of
/// warnings can neither fill memory nor block qpdf on a full pipe.
async fn read_capped(mut stream: impl AsyncRead + Unpin) -> std::io::Result<String> {
    let mut kept = Vec::new();
    (&mut stream)
        .take(MAX_STDERR_BYTES)
        .read_to_end(&mut kept)
        .await?;
    tokio::io::copy(&mut stream, &mut tokio::io::sink()).await?;
    Ok(String::from_utf8_lossy(&kept).trim().to_owned())
}

fn classify(stderr: &str, inputs: &[PathBuf]) -> MergeError {
    // Fatal lines start with "qpdf:"; the rest are warnings about repairs.
    let fatal: String = stderr
        .lines()
        .filter(|line| !line.starts_with("WARNING"))
        .collect::<Vec<_>>()
        .join("\n");
    // The failing file is named in the fatal line, or else it is the file
    // qpdf was reading last.
    let index = last_mentioned(&fatal, inputs).or_else(|| last_mentioned(stderr, inputs));
    if fatal.contains("password") {
        MergeError::Encrypted { index }
    } else {
        MergeError::Invalid { index }
    }
}

/// The input whose path appears last in `text`.
fn last_mentioned(text: &str, inputs: &[PathBuf]) -> Option<usize> {
    inputs
        .iter()
        .enumerate()
        .filter_map(|(index, path)| {
            text.rfind(path.to_string_lossy().as_ref())
                .map(|position| (position, index))
        })
        .max()
        .map(|(_, index)| index)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs() -> Vec<PathBuf> {
        (0..3)
            .map(|i| PathBuf::from(format!("/tmp/nexa-x/{i:03}.bin")))
            .collect()
    }

    #[test]
    fn a_password_error_names_the_locked_file() {
        let err = classify("qpdf: /tmp/nexa-x/001.bin: invalid password", &inputs());
        assert!(matches!(err, MergeError::Encrypted { index: Some(1) }));
    }

    #[test]
    fn the_fatal_line_wins_over_earlier_warnings() {
        let stderr = "WARNING: /tmp/nexa-x/000.bin: file is damaged\n\
                      WARNING: /tmp/nexa-x/000.bin: Attempting to reconstruct cross-reference table\n\
                      qpdf: /tmp/nexa-x/002.bin: unable to find trailer dictionary while recovering damaged file";
        let err = classify(stderr, &inputs());
        assert!(matches!(err, MergeError::Invalid { index: Some(2) }));
    }

    #[test]
    fn without_a_name_in_the_fatal_line_the_last_file_read_is_blamed() {
        let stderr = "WARNING: /tmp/nexa-x/001.bin: file is damaged\n\
                      qpdf: vector::_M_range_check: __n (which is 0) >= this->size() (which is 0)";
        let err = classify(stderr, &inputs());
        assert!(matches!(err, MergeError::Invalid { index: Some(1) }));
    }

    #[test]
    fn an_error_naming_no_input_has_no_index() {
        let err = classify("qpdf: out of memory", &inputs());
        assert!(matches!(err, MergeError::Invalid { index: None }));
    }

    #[tokio::test]
    async fn a_missing_program_is_reported_with_its_path() {
        let err = version(Path::new("/nonexistent/qpdf")).await.unwrap_err();
        let message = format!("{err:#}");
        assert!(
            message.contains("qpdf not found at QPDF_PATH (/nonexistent/qpdf)"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn long_error_output_is_capped_and_drained() {
        let data = vec![b'x'; 200 * 1024];
        let kept = read_capped(&data[..]).await.unwrap();
        assert_eq!(kept.len() as u64, MAX_STDERR_BYTES);
    }
}
