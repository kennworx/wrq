use super::*;
use axum::{
    body::Body,
    http::{header, Method},
};

#[test]
fn submit_is_dispatched_to_the_generated_router() {
    assert!(Adapter::handles_path("/api/v1/client/submit"));
    assert!(!Adapter::handles_path("/api/v1/jobs"));
}

#[test]
fn coordinator_fault_is_an_internal_server_error() {
    use axum::response::IntoResponse;
    let error = std::io::Error::other("coordinator unavailable");
    let response = refuse(error.into()).into_response();
    assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let body = wrq_runner::io_runtime()
        .block_on(axum::body::to_bytes(response.into_body(), 4096))
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["code"], 70);
    assert_eq!(body["error"], "coordinator unavailable");
}

#[test]
fn oversized_generated_response_is_refused_with_a_reason() {
    let adapter = Adapter {
        root: std::path::PathBuf::new(),
        router: Router::new().route(
            "/large",
            axum::routing::get(|| async { "x".repeat(CLIENT_RESPONSE_LIMIT + 1) }),
        ),
    };
    let request = axum::http::Request::builder()
        .uri("/large")
        .body(Body::empty())
        .unwrap();
    let (status, body) = wrq_runner::io_runtime().block_on(async {
        let response = adapter
            .respond_axum(request, None, std::time::Instant::now())
            .await;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        (status, body)
    });
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert!(body["error"].as_str().unwrap().contains("/large"));
    assert!(body["error"]
        .as_str()
        .unwrap()
        .contains(&(CLIENT_RESPONSE_LIMIT + 1).to_string()));
}

#[test]
fn oversized_response_without_size_says_the_bound() {
    let (parts, body) = oversized_response("/large", None).into_parts();
    assert_eq!(parts.status, StatusCode::PAYLOAD_TOO_LARGE);
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        body["error"],
        format!(
            "/large: response is more than {CLIENT_RESPONSE_LIMIT} bytes (limit {CLIENT_RESPONSE_LIMIT})"
        )
    );
}

#[test]
fn status_discards_an_oversized_envelope_with_a_marker() {
    let mut response = crate::Response {
        version: wrq_core::PROTOCOL_VERSION,
        forgejo_status: Some("x".repeat(1_000_000)),
        ..Default::default()
    };
    bound_status_jobs(&mut response, None).unwrap();
    assert!(response.truncated);
    assert_eq!(response.omitted, Some(0));
    assert!(serde_json::to_vec(&response).unwrap().len() < STATUS_RESPONSE_BYTES);
}

#[test]
fn generated_body_read_error_is_not_a_size_error() {
    let stream = tokio_stream::once(Err::<axum::body::Bytes, _>(std::io::Error::other("broken")));
    let response = axum::http::Response::new(Body::from_stream(stream));
    let error = wrq_runner::io_runtime()
        .block_on(read_generated_response(response, "/broken"))
        .unwrap_err();
    assert!(error
        .to_string()
        .contains("generated response could not be read"));
}

#[test]
fn adapter_supplies_reason_for_empty_server_error() {
    let adapter = Adapter {
        root: std::path::PathBuf::new(),
        router: Router::new().route(
            "/broken",
            axum::routing::get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        ),
    };
    let request = axum::http::Request::builder()
        .uri("/broken?secret=hidden")
        .body(Body::empty())
        .unwrap();
    let (status, body) = wrq_runner::io_runtime().block_on(async {
        let response = adapter
            .respond_axum(request, None, std::time::Instant::now())
            .await;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        (status, body)
    });
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let body = String::from_utf8_lossy(&body);
    assert!(body.contains("500 Internal Server Error: handler returned an empty error"));
}

#[test]
fn adapter_reports_oversized_non_submit_request() {
    let adapter = Adapter {
        root: std::path::PathBuf::new(),
        router: Router::new(),
    };
    let request = axum::http::Request::builder()
        .method(Method::POST)
        .uri("/other")
        .body(Body::from(vec![b'x'; 1_048_577]))
        .unwrap();
    let (status, body) = wrq_runner::io_runtime().block_on(async {
        let response = adapter
            .respond_axum(request, None, std::time::Instant::now())
            .await;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        (status, body)
    });
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    let body = String::from_utf8_lossy(&body);
    assert!(body.contains("request body too large"));
}

#[test]
fn adapter_preserves_nonempty_server_error() {
    let adapter = Adapter {
        root: std::path::PathBuf::new(),
        router: Router::new().route(
            "/broken",
            axum::routing::get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "failure") }),
        ),
    };
    let request = axum::http::Request::builder()
        .uri("/broken")
        .body(Body::empty())
        .unwrap();
    let (status, body) = wrq_runner::io_runtime().block_on(async {
        let response = adapter
            .respond_axum(request, None, std::time::Instant::now())
            .await;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        (status, body)
    });
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(body.as_ref(), b"failure");
}

#[test]
fn adapter_preserves_request_and_response_bodies_and_status() {
    let adapter = Adapter {
        root: std::path::PathBuf::new(),
        router: Router::new().route(
            "/echo",
            axum::routing::post(|body: String| async move { (StatusCode::IM_A_TEAPOT, body) }),
        ),
    };
    let request = axum::http::Request::builder()
        .method(Method::POST)
        .uri("/echo")
        .body(Body::from("hello"))
        .unwrap();
    let (status, body) = wrq_runner::io_runtime().block_on(async {
        let response = adapter
            .respond_axum(request, None, std::time::Instant::now())
            .await;
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        (status, body)
    });
    assert_eq!(status, StatusCode::IM_A_TEAPOT);
    assert_eq!(body.as_ref(), b"hello");

    // Content-Length > 65 MiB on /api/v1/client/submit -> 413
    let huge_req = axum::http::Request::builder()
        .method(Method::POST)
        .uri("/api/v1/client/submit")
        .header(header::CONTENT_LENGTH, "100000000")
        .body(Body::empty())
        .unwrap();
    let (status, _) = wrq_runner::io_runtime().block_on(async {
        let resp = adapter
            .respond_axum(huge_req, None, std::time::Instant::now())
            .await;
        (resp.status(), ())
    });
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    // Err result in generated_axum_response -> 500
    let (err_resp, len) =
        Adapter::generated_axum_response(Err(anyhow::anyhow!("adapter failure")), "/x");
    assert_eq!(err_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert!(len > 0);
}
