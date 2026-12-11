//! Cross-cutting HTTP middleware: request IDs, logging, security headers, CORS,
//! the default body limit and per-IP rate limiting.

use std::{net::IpAddr, sync::Arc, time::Duration};

use anyhow::anyhow;
use axum::{
    Router,
    body::Body,
    extract::DefaultBodyLimit,
    http::{HeaderValue, Method, Request, header},
    response::{IntoResponse, Response},
};
use governor::middleware::NoOpMiddleware;
use tower::ServiceBuilder;
use tower_governor::{
    GovernorError, GovernorLayer,
    governor::GovernorConfigBuilder,
    key_extractor::{KeyExtractor, PeerIpKeyExtractor, SmartIpKeyExtractor},
};
use tower_http::{
    catch_panic::CatchPanicLayer,
    cors::{AllowOrigin, CorsLayer},
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    set_header::SetResponseHeaderLayer,
    trace::{DefaultOnResponse, TraceLayer},
};
use tracing::Level;

use crate::{
    config::{Config, RateLimit},
    error::{AppError, rate_limited},
};

/// Body limit for every route unless a route raises it explicitly
/// (file upload routes do, in `upload::protect`).
pub const DEFAULT_BODY_LIMIT_BYTES: usize = 64 * 1024;

pub fn apply_layers(router: Router, config: &Config) -> Router {
    // ServiceBuilder applies layers top to bottom: the first one sees the request first.
    let middleware = ServiceBuilder::new()
        .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
        .layer(
            TraceLayer::new_for_http()
                .make_span_with(|request: &Request<_>| {
                    let request_id = request
                        .headers()
                        .get("x-request-id")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("-");
                    tracing::info_span!(
                        "request",
                        method = %request.method(),
                        path = %request.uri().path(),
                        request_id = %request_id,
                    )
                })
                .on_response(DefaultOnResponse::new().level(Level::INFO)),
        )
        .layer(PropagateRequestIdLayer::x_request_id())
        // A panicking handler becomes a JSON 500 instead of a dropped
        // connection. Inside the trace layer, so it is logged with its request.
        .layer(CatchPanicLayer::custom(panic_response))
        .layer(SetResponseHeaderLayer::overriding(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        .layer(cors(config));

    router
        .layer(DefaultBodyLimit::max(DEFAULT_BODY_LIMIT_BYTES))
        .layer(middleware)
}

fn panic_response(panic: Box<dyn std::any::Any + Send + 'static>) -> Response {
    let message = panic
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| panic.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".to_owned());
    AppError::Internal(anyhow!("handler panicked: {message}")).into_response()
}

fn cors(config: &Config) -> CorsLayer {
    CorsLayer::new()
        .allow_origin(AllowOrigin::list(config.cors_allowed_origins.clone()))
        .allow_methods([Method::GET, Method::POST])
        .allow_headers([header::CONTENT_TYPE])
        // Retry-After lets the frontend say how long to wait after a 429.
        .expose_headers([header::CONTENT_DISPOSITION, header::RETRY_AFTER])
        .max_age(Duration::from_secs(60 * 60))
}

/// Identifies clients by IP for rate limiting. Uses the TCP peer address
/// unless `TRUST_PROXY_HEADERS` is on, in which case `X-Forwarded-For` and
/// friends win. Those headers are client-controlled unless a proxy overwrites
/// them, so trusting them anywhere else would let anyone dodge the limit.
#[derive(Debug, Clone, Copy)]
pub struct ClientIp {
    trust_proxy_headers: bool,
}

impl KeyExtractor for ClientIp {
    type Key = IpAddr;

    fn extract<T>(&self, req: &Request<T>) -> Result<IpAddr, GovernorError> {
        if self.trust_proxy_headers {
            SmartIpKeyExtractor.extract(req)
        } else {
            PeerIpKeyExtractor.extract(req)
        }
    }
}

pub type RateLimitLayer = GovernorLayer<ClientIp, NoOpMiddleware, Body>;

/// A per-IP rate limiter for one group of routes. Rejections use the standard
/// JSON error format with a `Retry-After` header.
///
/// Needs `ConnectInfo<SocketAddr>` on requests (`main.rs` serves with
/// `into_make_service_with_connect_info`); without it every request fails with 500.
pub fn rate_limit(limit: RateLimit, trust_proxy_headers: bool) -> RateLimitLayer {
    let config = GovernorConfigBuilder::default()
        .key_extractor(ClientIp {
            trust_proxy_headers,
        })
        .per_second(limit.refill_secs.get())
        .burst_size(limit.burst.get())
        .finish()
        .expect("burst and refill are non-zero");

    // The limiter keeps one entry per IP it has seen. Drop idle ones now and
    // then; the task ends on its own once the limiter is dropped.
    let limiter = Arc::downgrade(config.limiter());
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(60));
            loop {
                tick.tick().await;
                let Some(limiter) = limiter.upgrade() else {
                    break;
                };
                limiter.retain_recent();
                limiter.shrink_to_fit();
            }
        });
    }

    GovernorLayer::new(config).error_handler(rate_limit_error)
}

fn rate_limit_error(error: GovernorError) -> Response {
    match error {
        // governor rounds the wait down to whole seconds; round up instead so
        // a client that waits exactly that long isn't rejected again.
        GovernorError::TooManyRequests { wait_time, .. } => rate_limited(wait_time + 1),
        other => AppError::Internal(anyhow!("rate limiter failed: {other}")).into_response(),
    }
}
