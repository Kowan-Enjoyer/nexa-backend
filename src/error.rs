//! The shared error type. Every API error leaves the server as
//! `{ "error": "<human message>", "code": "<stable_code>" }`.

use axum::{
    Json,
    extract::rejection::JsonRejection,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;

pub type AppResult<T> = Result<T, AppError>;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    /// A problem with the request. The message is shown to the user.
    #[error("{message}")]
    Client {
        status: StatusCode,
        code: &'static str,
        message: String,
    },
    /// A bug or infrastructure failure. Details are logged, never returned.
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl AppError {
    pub fn client(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self::Client {
            status,
            code,
            message: message.into(),
        }
    }

    pub fn not_found() -> Self {
        Self::client(
            StatusCode::NOT_FOUND,
            "not_found",
            "The requested resource was not found.",
        )
    }
}

/// axum's own JSON rejections are plain text; convert them so every API error
/// has the same shape.
impl From<JsonRejection> for AppError {
    fn from(rejection: JsonRejection) -> Self {
        if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
            Self::client(
                StatusCode::PAYLOAD_TOO_LARGE,
                "request_too_large",
                "The request is too large.",
            )
        } else {
            tracing::debug!(%rejection, "rejected JSON body");
            Self::client(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                "The request body must be valid JSON in the expected format.",
            )
        }
    }
}

/// A `429` in the standard error format, with `Retry-After`.
pub fn rate_limited(retry_after_secs: u64) -> Response {
    let unit = if retry_after_secs == 1 {
        "second"
    } else {
        "seconds"
    };
    let mut response = AppError::client(
        StatusCode::TOO_MANY_REQUESTS,
        "rate_limited",
        format!("Too many requests. Try again in {retry_after_secs} {unit}."),
    )
    .into_response();
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, retry_after_secs.into());
    response
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    error: &'a str,
    code: &'a str,
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        match self {
            Self::Client {
                status,
                code,
                message,
            } => (
                status,
                Json(ErrorBody {
                    error: &message,
                    code,
                }),
            )
                .into_response(),
            Self::Internal(err) => {
                tracing::error!(error = ?err, "internal error");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(ErrorBody {
                        error: "Something went wrong on our side. Please try again.",
                        code: "internal",
                    }),
                )
                    .into_response()
            }
        }
    }
}
