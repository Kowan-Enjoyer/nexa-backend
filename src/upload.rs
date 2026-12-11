//! Shared file-upload pipeline: streams a multipart request into a fresh
//! `nexa-*` temp directory, one file at a time and in order, enforcing the
//! limits as bytes arrive (nothing is buffered whole in memory) and checking
//! each file's type from its first bytes, never from its name or the
//! client's `Content-Type`.
//!
//! The directory is deleted when the returned [`Upload`] is dropped, on every
//! path including errors and panics.

use std::path::{Path, PathBuf};

use anyhow::Context;
use axum::{
    Router,
    extract::{
        DefaultBodyLimit, FromRequest, Multipart, Request,
        multipart::{Field, MultipartError},
    },
    http::{StatusCode, header},
};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;

use crate::{
    config::{Config, UploadLimits},
    error::{AppError, AppResult},
    http,
    jobs::TEMP_DIR_PREFIX,
    state::AppState,
};

/// The multipart field every file must be sent in, repeated once per file.
pub const FIELD_NAME: &str = "files";

/// Room for multipart boundaries and part headers on top of the file bytes.
const MULTIPART_OVERHEAD_BYTES: u64 = 1024 * 1024;

/// How far into a file to look for its signature. PDFs may have up to 1 KB
/// of junk before `%PDF-`.
const SNIFF_BYTES: usize = 1024;

/// Longest client file name kept for error messages.
const MAX_NAME_CHARS: usize = 80;

const MB: u64 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Jpeg,
    Png,
    Pdf,
}

impl FileKind {
    /// Identifies a file from its first bytes.
    pub fn sniff(head: &[u8]) -> Option<Self> {
        if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
            Some(Self::Jpeg)
        } else if head.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else if head[..head.len().min(SNIFF_BYTES)]
            .windows(5)
            .any(|window| window == b"%PDF-")
        {
            Some(Self::Pdf)
        } else {
            None
        }
    }

    /// The usual file extension. Spooled files carry it, because some tools
    /// decide by extension what they may open (e.g. Ubuntu confines qpdf to
    /// `*.pdf` files with AppArmor).
    pub fn extension(self) -> &'static str {
        match self {
            Self::Jpeg => "jpg",
            Self::Png => "png",
            Self::Pdf => "pdf",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Jpeg => "jpeg",
            Self::Png => "png",
            Self::Pdf => "pdf",
        }
    }
}

/// What one tool accepts.
#[derive(Debug, Clone, Copy)]
pub struct UploadRules {
    pub accept: &'static [FileKind],
    /// For messages: "File 2 (notes.txt) isn't {what}."
    pub what: &'static str,
    pub min_files: usize,
}

#[derive(Debug)]
pub struct UploadedFile {
    /// Generated name inside the request's temp directory: position and
    /// detected type, e.g. `000.pdf`, `001.jpg`.
    pub path: PathBuf,
    pub kind: FileKind,
    pub size: u64,
    /// The client's file name, cleaned up. Only for messages: never use it
    /// as a path or pass it to another program.
    pub name: Option<String>,
}

/// Files of one request, in the order they were sent.
#[derive(Debug)]
pub struct Upload {
    pub files: Vec<UploadedFile>,
    dir: TempDir,
}

impl Upload {
    /// The request's temp directory, e.g. for writing the output next to the
    /// inputs. Deleted when the `Upload` is dropped.
    pub fn dir(&self) -> &Path {
        self.dir.path()
    }

    /// "File 3 (scan.pdf)": how messages refer to the file at `index`.
    pub fn describe(&self, index: usize) -> String {
        FileRef {
            number: index + 1,
            name: self.files.get(index).and_then(|file| file.name.as_deref()),
        }
        .to_string()
    }
}

/// Applies the upload body limit and the upload rate limiter to every route in
/// `routes`. All routes share one limiter, so switching tools doesn't give a
/// client a fresh allowance. The limiter runs first, before any body is read.
pub fn protect(routes: Router<AppState>, config: &Config) -> Router<AppState> {
    routes
        .route_layer(DefaultBodyLimit::max(body_limit_bytes(
            &config.upload_limits,
        )))
        .route_layer(http::rate_limit(
            config.uploads_rate_limit,
            config.trust_proxy_headers,
        ))
}

fn body_limit_bytes(limits: &UploadLimits) -> usize {
    usize::try_from(limits.max_request_bytes + MULTIPART_OVERHEAD_BYTES).unwrap_or(usize::MAX)
}

/// Streams the request's files to disk. See the module docs.
pub async fn spool(state: &AppState, request: Request, rules: &UploadRules) -> AppResult<Upload> {
    let limits = state.config.upload_limits;

    // Refuse an obviously oversized upload before reading any of it.
    let declared_length = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    if declared_length.is_some_and(|len| len > limits.max_request_bytes + MULTIPART_OVERHEAD_BYTES)
    {
        return Err(request_too_large(&limits));
    }

    let mut multipart = Multipart::from_request(request, state)
        .await
        .map_err(|rejection| {
            tracing::debug!(%rejection, "rejected multipart request");
            invalid_multipart()
        })?;

    let dir = tempfile::Builder::new()
        .prefix(TEMP_DIR_PREFIX)
        .tempdir_in(&state.config.temp_dir)
        .with_context(|| {
            format!(
                "could not create a temp directory in {}",
                state.config.temp_dir.display()
            )
        })?;

    let mut files = Vec::new();
    let mut total = 0_u64;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|err| multipart_error(&err, &limits))?
    {
        let index = files.len();
        if field.name() != Some(FIELD_NAME) {
            return Err(AppError::client(
                StatusCode::BAD_REQUEST,
                "unexpected_field",
                format!(
                    "Unexpected form field {:?}. Send every file in a field named \"{FIELD_NAME}\".",
                    field.name().unwrap_or_default()
                ),
            ));
        }
        if index >= limits.max_files {
            return Err(AppError::client(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_many_files",
                format!("You can upload at most {} files at once.", limits.max_files),
            ));
        }
        let name = field.file_name().and_then(clean_name);
        let path = dir.path().join(format!("{index:03}.bin"));
        let file = FileRef {
            number: index + 1,
            name: name.as_deref(),
        };
        let (size, kind) = write_field(field, &path, &file, &limits, &mut total, rules).await?;
        // The type is known only once the bytes arrived: name the file after it.
        let typed_path = path.with_extension(kind.extension());
        tokio::fs::rename(&path, &typed_path)
            .await
            .with_context(|| format!("could not rename {}", path.display()))?;
        let path = typed_path;
        files.push(UploadedFile {
            path,
            kind,
            size,
            name,
        });
    }

    if files.is_empty() {
        return Err(AppError::client(
            StatusCode::BAD_REQUEST,
            "no_files",
            "Add at least one file.",
        ));
    }
    if files.len() < rules.min_files {
        return Err(AppError::client(
            StatusCode::BAD_REQUEST,
            "not_enough_files",
            format!("Add at least {} files.", rules.min_files),
        ));
    }
    Ok(Upload { files, dir })
}

/// "File 3 (scan.png)" in messages.
struct FileRef<'a> {
    number: usize,
    name: Option<&'a str>,
}

impl std::fmt::Display for FileRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.name {
            Some(name) => write!(f, "File {} ({name})", self.number),
            None => write!(f, "File {}", self.number),
        }
    }
}

/// Copies one field to `path`, chunk by chunk, and identifies its type as
/// soon as enough bytes have arrived.
async fn write_field(
    mut field: Field<'_>,
    path: &Path,
    file: &FileRef<'_>,
    limits: &UploadLimits,
    total: &mut u64,
    rules: &UploadRules,
) -> AppResult<(u64, FileKind)> {
    let mut out = tokio::fs::File::create(path)
        .await
        .with_context(|| format!("could not create {}", path.display()))?;
    let mut size = 0_u64;
    let mut head = Vec::with_capacity(SNIFF_BYTES);
    let mut kind = None;

    while let Some(chunk) = field
        .chunk()
        .await
        .map_err(|err| multipart_error(&err, limits))?
    {
        let len = chunk.len() as u64;
        size += len;
        *total += len;
        if size > limits.max_file_bytes {
            return Err(AppError::client(
                StatusCode::PAYLOAD_TOO_LARGE,
                "file_too_large",
                format!(
                    "{file} is larger than {} MB.",
                    limits.max_file_bytes.div_ceil(MB)
                ),
            ));
        }
        if *total > limits.max_request_bytes {
            return Err(request_too_large(limits));
        }
        if kind.is_none() {
            let wanted = SNIFF_BYTES - head.len();
            head.extend_from_slice(&chunk[..chunk.len().min(wanted)]);
            if head.len() == SNIFF_BYTES {
                kind = Some(check_kind(&head, file, rules)?);
            }
        }
        out.write_all(&chunk)
            .await
            .with_context(|| format!("could not write {}", path.display()))?;
    }
    // tokio writes in the background; make sure everything reached the file.
    out.flush()
        .await
        .with_context(|| format!("could not write {}", path.display()))?;

    let kind = match kind {
        Some(kind) => kind,
        None => check_kind(&head, file, rules)?,
    };
    Ok((size, kind))
}

fn check_kind(head: &[u8], file: &FileRef<'_>, rules: &UploadRules) -> AppResult<FileKind> {
    FileKind::sniff(head)
        .filter(|kind| rules.accept.contains(kind))
        .ok_or_else(|| {
            AppError::client(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                "unsupported_file_type",
                format!("{file} isn't {}.", rules.what),
            )
        })
}

fn request_too_large(limits: &UploadLimits) -> AppError {
    AppError::client(
        StatusCode::PAYLOAD_TOO_LARGE,
        "request_too_large",
        format!(
            "The files are larger than {} MB in total.",
            limits.max_request_bytes.div_ceil(MB)
        ),
    )
}

fn invalid_multipart() -> AppError {
    AppError::client(
        StatusCode::BAD_REQUEST,
        "invalid_multipart",
        "The upload couldn't be read. Please try again.",
    )
}

fn multipart_error(err: &MultipartError, limits: &UploadLimits) -> AppError {
    if err.status() == StatusCode::PAYLOAD_TOO_LARGE {
        request_too_large(limits)
    } else {
        tracing::debug!(error = %err.body_text(), "could not read multipart body");
        invalid_multipart()
    }
}

/// Keeps the last path segment, drops control characters and caps the
/// length, so a name is safe to show in a message.
fn clean_name(raw: &str) -> Option<String> {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_NAME_CHARS)
        .collect();
    let cleaned = cleaned.trim();
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sniffs_files_by_their_first_bytes() {
        assert_eq!(
            FileKind::sniff(&[0xFF, 0xD8, 0xFF, 0xE0]),
            Some(FileKind::Jpeg)
        );
        assert_eq!(
            FileKind::sniff(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"),
            Some(FileKind::Png)
        );
        assert_eq!(FileKind::sniff(b"%PDF-1.7\n"), Some(FileKind::Pdf));

        let mut junk_then_pdf = vec![b'x'; SNIFF_BYTES - 5];
        junk_then_pdf.extend_from_slice(b"%PDF-");
        assert_eq!(FileKind::sniff(&junk_then_pdf), Some(FileKind::Pdf));

        let mut too_late = vec![b'x'; SNIFF_BYTES];
        too_late.extend_from_slice(b"%PDF-");
        assert_eq!(FileKind::sniff(&too_late), None);

        for other in [&b""[..], b"hello", b"GIF89a", b"\x89PN", &[0xFF, 0xD8]] {
            assert_eq!(FileKind::sniff(other), None, "{other:?}");
        }
    }

    #[test]
    fn cleans_client_file_names_for_messages() {
        assert_eq!(clean_name("scan.png").as_deref(), Some("scan.png"));
        assert_eq!(
            clean_name("C:\\fakepath\\photo 1.jpg").as_deref(),
            Some("photo 1.jpg")
        );
        assert_eq!(clean_name("../../etc/passwd").as_deref(), Some("passwd"));
        assert_eq!(clean_name("a\nb\u{7}c.pdf").as_deref(), Some("abc.pdf"));
        assert_eq!(clean_name("   ").as_deref(), None);
        assert_eq!(clean_name("dir/").as_deref(), None);
        assert_eq!(
            clean_name(&"é".repeat(200)).map(|n| n.chars().count()),
            Some(MAX_NAME_CHARS)
        );
    }

    #[test]
    fn file_refs_read_naturally() {
        let named = FileRef {
            number: 3,
            name: Some("scan.png"),
        };
        assert_eq!(named.to_string(), "File 3 (scan.png)");
        let unnamed = FileRef {
            number: 1,
            name: None,
        };
        assert_eq!(unnamed.to_string(), "File 1");
    }
}
