use axum::{
    Json,
    extract::{Path, State, rejection::JsonRejection},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};

use super::{
    code, pages,
    repo::{self, Lookup},
    validate,
};
use crate::{
    error::{AppError, AppResult},
    state::AppState,
};

#[derive(Deserialize)]
pub struct CreateLink {
    url: String,
    /// Optional custom ending. Missing, `null` or blank means "generate one".
    #[serde(default)]
    alias: Option<String>,
}

#[derive(Serialize)]
pub struct CreatedLink {
    code: String,
    short_url: String,
    url: String,
}

/// `POST /api/links`
pub async fn create_link(
    State(state): State<AppState>,
    body: Result<Json<CreateLink>, JsonRejection>,
) -> AppResult<(StatusCode, Json<CreatedLink>)> {
    let Json(CreateLink { url, alias }) = body?;
    let target = validate::target_url(&url, &state.config.blocked_link_hosts)?;
    let alias = alias.as_deref().map(str::trim).filter(|a| !a.is_empty());
    let code = match alias {
        Some(alias) => {
            code::check_alias(alias)?;
            if !repo::insert(&state.db, alias, target.as_str()).await? {
                return Err(AppError::client(
                    StatusCode::CONFLICT,
                    "alias_taken",
                    "That ending is already taken. Please choose another one.",
                ));
            }
            alias.to_owned()
        }
        None => repo::create(&state.db, target.as_str(), code::generate).await?,
    };
    tracing::info!(%code, custom = alias.is_some(), "short link created");
    Ok((
        StatusCode::CREATED,
        Json(CreatedLink {
            short_url: format!("{}/{code}", state.config.short_link_base_url),
            code,
            url: target.into(),
        }),
    ))
}

/// `GET /{code}`: 302 to the target, or an HTML 404/410 page.
///
/// 302 rather than 301 because browsers cache 301s forever, which would keep
/// disabled links working for anyone who had already opened them.
pub async fn follow_link(
    State(state): State<AppState>,
    Path(code): Path<String>,
) -> AppResult<Response> {
    let frontend = &state.config.frontend_url;
    if !code::is_valid(&code) {
        return Ok(pages::not_found(frontend));
    }
    Ok(match repo::find(&state.db, &code).await? {
        Lookup::Active { target_url } => found(&target_url)?,
        Lookup::Disabled => pages::gone(frontend),
        Lookup::Missing => pages::not_found(frontend),
    })
}

/// `GET /`: people who visit the bare short domain land on the website.
pub async fn root(State(state): State<AppState>) -> AppResult<Response> {
    found(&state.config.frontend_url)
}

fn found(location: &str) -> AppResult<Response> {
    let location = HeaderValue::try_from(location)
        .map_err(|err| anyhow::anyhow!("stored URL is not a valid header value: {err}"))?;
    Ok((
        StatusCode::FOUND,
        [
            (header::LOCATION, location),
            // Don't tell the target which short link the visitor came from.
            (
                header::REFERRER_POLICY,
                HeaderValue::from_static("no-referrer"),
            ),
        ],
    )
        .into_response())
}
