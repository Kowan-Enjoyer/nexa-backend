mod common;

use axum::{Router, routing::get as get_route};
use axum::{
    body::Body,
    http::{Method, Request, StatusCode, header},
};
use common::{FRONTEND_ORIGIN, get, send, test_app, test_config};
use nexa_backend::http::apply_layers;
use serde_json::json;

#[tokio::test]
async fn health_returns_ok_json() {
    let res = send(test_app(), get("/health")).await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(res.json(), json!({ "status": "ok" }));
}

#[tokio::test]
async fn unknown_route_returns_json_404() {
    let res = send(test_app(), get("/api/does-not-exist")).await;
    assert_eq!(res.status, StatusCode::NOT_FOUND);
    assert_eq!(res.json()["code"], "not_found");
    assert!(res.json()["error"].is_string());
}

#[tokio::test]
async fn every_response_has_request_id_and_nosniff() {
    let res = send(test_app(), get("/health")).await;
    let request_id = res.headers.get("x-request-id").expect("x-request-id set");
    assert!(!request_id.is_empty());
    assert_eq!(res.headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
}

#[tokio::test]
async fn client_request_id_is_propagated() {
    let req = Request::get("/health")
        .header("x-request-id", "abc-123")
        .body(Body::empty())
        .unwrap();
    let res = send(test_app(), req).await;
    assert_eq!(res.headers["x-request-id"], "abc-123");
}

fn preflight(origin: &str) -> Request<Body> {
    Request::builder()
        .method(Method::OPTIONS)
        .uri("/api/links")
        .header(header::ORIGIN, origin)
        .header(header::ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .header(header::ACCESS_CONTROL_REQUEST_HEADERS, "content-type")
        .body(Body::empty())
        .unwrap()
}

#[tokio::test]
async fn cors_preflight_allows_frontend_origin() {
    let res = send(test_app(), preflight(FRONTEND_ORIGIN)).await;
    assert_eq!(res.status, StatusCode::OK);
    assert_eq!(
        res.headers[header::ACCESS_CONTROL_ALLOW_ORIGIN],
        FRONTEND_ORIGIN
    );
    let methods = res.headers[header::ACCESS_CONTROL_ALLOW_METHODS]
        .to_str()
        .unwrap();
    assert!(methods.contains("POST"), "allowed methods: {methods}");
    let headers = res.headers[header::ACCESS_CONTROL_ALLOW_HEADERS]
        .to_str()
        .unwrap();
    assert!(
        headers.contains("content-type"),
        "allowed headers: {headers}"
    );
}

#[tokio::test]
async fn cors_preflight_rejects_unknown_origin() {
    let res = send(test_app(), preflight("https://evil.example")).await;
    assert!(
        !res.headers
            .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN),
        "unknown origin must not be allowed"
    );
}

#[tokio::test]
async fn cors_exposes_content_disposition_on_real_requests() {
    let req = Request::get("/health")
        .header(header::ORIGIN, FRONTEND_ORIGIN)
        .body(Body::empty())
        .unwrap();
    let res = send(test_app(), req).await;
    assert_eq!(
        res.headers[header::ACCESS_CONTROL_ALLOW_ORIGIN],
        FRONTEND_ORIGIN
    );
    let exposed = res.headers[header::ACCESS_CONTROL_EXPOSE_HEADERS]
        .to_str()
        .unwrap()
        .to_ascii_lowercase();
    assert!(
        exposed.contains("content-disposition"),
        "exposed: {exposed}"
    );
}

#[tokio::test]
async fn wrong_method_returns_json_405() {
    let res = send(test_app(), get("/api/pdf/merge")).await;
    assert_eq!(res.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(res.json()["code"], "method_not_allowed");
}

#[tokio::test]
async fn a_panicking_handler_returns_json_500() {
    let router: Router = Router::new().route(
        "/boom",
        get_route(|| async {
            panic!("boom");
            #[allow(unreachable_code)]
            ""
        }),
    );
    let res = send(apply_layers(router, &test_config()), get("/boom")).await;
    assert_eq!(res.status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(res.json()["code"], "internal");
    assert!(res.headers.contains_key("x-request-id"));
}
