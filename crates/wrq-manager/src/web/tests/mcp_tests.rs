use super::*;
use axum::routing::{get, post};

fn stub_router() -> Router {
    Router::new()
        .route(
            "/api/v1/status",
            get(|| async { r#"{"queue_hold":null,"recovering":false}"# }),
        )
        .route(
            "/api/v1/hosts",
            get(|| async {
                r#"[{"host":"host1","state":"up","available":true,"cpus":[{"id":0,"borrowed":true,"job":"j1"}],"waiting":[{"id":"j2","waiting_for":"cpus"}]}]"#
            }),
        )
        .route(
            "/api/v1/jobs",
            get(|| async {
                r#"[{"id":"j1","name":"check","kind":"tla","state":"running","live":true,"source":{"project":"demo","branch":"main"},"elapsed_s":12},{"id":"j2","name":"test","kind":"container","state":"queued","live":true,"source":{"project":"demo","branch":"main"},"queued_s_ago":5}]"#
            }),
        )
        .route(
            "/api/v1/jobs/{id}",
            get(|| async {
                r#"{"id":"j1","name":"check","kind":"tla","state":"running","last_output_s_ago":2,"source":{"project":"demo","branch":"main"},"tla":{"running_s":10,"cap_s":300,"levels":[[1,1,10,5,2]]}}"#
            }),
        )
        .route(
            "/api/v1/jobs/{id}/log",
            get(|| async {
                r#"{"from":0,"total":2,"lines":["line1","line2"],"streams":["stdout"],"services":[],"ended":false,"reset":false}"#
            }),
        )
        .route(
            "/api/v1/history",
            get(|| async {
                r#"{"jobs":[{"id":"j0","name":"old","kind":"container","state":"ended","source":{"project":"demo","branch":"main"},"elapsed_s":30}]}"#
            }),
        )
        .route(
            "/api/v1/history/runs",
            get(|| async {
                r#"{"key":{"project":"demo"},"reference":"r1","runs":[{"run":"r1","outcome":"passed","complete":true}]}"#
            }),
        )
        .route("/api/v1/jobs/{id}/cancel", post(|| async { r#"{"ok":true}"# }))
        .route("/api/v1/jobs/{id}/pause", post(|| async { r#"{"ok":true}"# }))
        .route("/api/v1/jobs/{id}/resume", post(|| async { r#"{"ok":true}"# }))
}

async fn post_mcp(router: Router, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(Method::POST)
        .uri("/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = handle_mcp(req, router).await;
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), MAX_MCP_BODY_BYTES)
        .await
        .unwrap();
    let json = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, json)
}

// r[verify mcp.tools]
#[test]
fn mcp_initialize_list_notifications_and_all_tools() {
    wrq_runner::io_runtime().block_on(async {
        let router = stub_router();

        // initialize & ping
        let (status, init) = post_mcp(
            router.clone(),
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2025-06-18" }
            }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(init["result"]["protocolVersion"], "2025-06-18");

        let (status, ping) = post_mcp(
            router.clone(),
            json!({ "jsonrpc": "2.0", "id": 10, "method": "ping" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ping["result"], json!({}));

        // notification -> 202 Accepted
        let (status, body) = post_mcp(
            router.clone(),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
        )
        .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        assert_eq!(body, Value::Null);

        // tools/list includes all 8 read + control tools
        let (status, list) = post_mcp(
            router.clone(),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "wrq_status",
                "wrq_hosts",
                "wrq_job",
                "wrq_log",
                "wrq_history",
                "wrq_cancel",
                "wrq_pause",
                "wrq_resume",
            ]
        );

        // wrq_status (with ended=5)
        let (_, status_call) = post_mcp(
            router.clone(),
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "wrq_status", "arguments": { "project": "demo", "ended": 5 } }
            }),
        )
        .await;
        assert_eq!(
            status_call["result"]["structuredContent"]["jobs"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            status_call["result"]["structuredContent"]["ended"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        // wrq_hosts
        let (_, hosts_call) = post_mcp(
            router.clone(),
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": { "name": "wrq_hosts", "arguments": {} }
            }),
        )
        .await;
        assert_eq!(
            hosts_call["result"]["structuredContent"]["hosts"][0]["host"],
            json!("host1")
        );

        // wrq_job
        let (_, job_call) = post_mcp(
            router.clone(),
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": { "name": "wrq_job", "arguments": { "id": "j1" } }
            }),
        )
        .await;
        assert_eq!(
            job_call["result"]["structuredContent"]["tla"]["levels_total"],
            json!(1)
        );

        // wrq_log
        let (_, log_call) = post_mcp(
            router.clone(),
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": { "name": "wrq_log", "arguments": { "id": "j1", "from": 0, "count": 10, "stream": "stdout" } }
            }),
        )
        .await;
        assert_eq!(
            log_call["result"]["structuredContent"]["lines"],
            json!(["line1", "line2"])
        );

        // wrq_history
        let (_, hist_call) = post_mcp(
            router.clone(),
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "wrq_history",
                    "arguments": {
                        "project": "demo",
                        "job": "check",
                        "configuration": "cfg",
                        "complete": true,
                        "outcome": "passed",
                        "limit": 5
                    }
                }
            }),
        )
        .await;
        assert_eq!(
            hist_call["result"]["structuredContent"]["total"],
            json!(1)
        );

        // wrq_cancel, wrq_pause, wrq_resume
        for (name, args) in [
            ("wrq_cancel", json!({ "id": "j1" })),
            ("wrq_pause", json!({ "id": "j1" })),
            (
                "wrq_resume",
                json!({ "id": "j1", "size": "large", "timeout_secs": 600 }),
            ),
        ] {
            let (status, resp) = post_mcp(
                router.clone(),
                json!({
                    "jsonrpc": "2.0",
                    "id": 8,
                    "method": "tools/call",
                    "params": { "name": name, "arguments": args }
                }),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            assert_eq!(resp["result"]["structuredContent"]["ok"], json!(true));
        }
    });
}

// r[verify mcp.requests]
#[test]
fn mcp_rejects_non_post_bad_json_unknown_method_and_invalid_args() {
    wrq_runner::io_runtime().block_on(async {
        let router = stub_router();

        // GET /mcp -> 405
        let get_req = Request::builder()
            .method(Method::GET)
            .uri("/mcp")
            .body(Body::empty())
            .unwrap();
        let resp = handle_mcp(get_req, router.clone()).await;
        assert_eq!(resp.status(), StatusCode::METHOD_NOT_ALLOWED);

        // Bad JSON -> 400 + -32700
        let bad_req = Request::builder()
            .method(Method::POST)
            .uri("/mcp")
            .body(Body::from("{not-json"))
            .unwrap();
        let resp = handle_mcp(bad_req, router.clone()).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // Unknown method -> -32601
        let (_, unknown_method) = post_mcp(
            router.clone(),
            json!({ "jsonrpc": "2.0", "id": 1, "method": "nope" }),
        )
        .await;
        assert_eq!(unknown_method["error"]["code"], json!(-32601));

        // Unknown tool -> -32602
        let (_, unknown_tool) = post_mcp(
            router.clone(),
            json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": { "name": "no_such" } }),
        )
        .await;
        assert_eq!(unknown_tool["error"]["code"], json!(-32602));

        // Bad job id -> isError: true
        let (_, bad_id) = post_mcp(
            router.clone(),
            json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": { "name": "wrq_cancel", "arguments": { "id": "../bad" } } }),
        )
        .await;
        assert_eq!(bad_id["result"]["isError"], json!(true));

        // Unknown argument -> isError: true
        let (_, bad_arg) = post_mcp(
            router.clone(),
            json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call", "params": { "name": "wrq_hosts", "arguments": { "extra": 1 } } }),
        )
        .await;
        assert_eq!(bad_arg["result"]["isError"], json!(true));

        // Bad number/flag/text types
        let (_, bad_num) = post_mcp(
            router.clone(),
            json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call", "params": { "name": "wrq_status", "arguments": { "ended": "nope" } } }),
        )
        .await;
        assert_eq!(bad_num["result"]["isError"], json!(true));

        let (_, out_of_range) = post_mcp(
            router.clone(),
            json!({ "jsonrpc": "2.0", "id": 6, "method": "tools/call", "params": { "name": "wrq_status", "arguments": { "ended": 999_999 } } }),
        )
        .await;
        assert_eq!(out_of_range["result"]["isError"], json!(true));

        let (_, bad_text) = post_mcp(
            router.clone(),
            json!({ "jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": { "name": "wrq_status", "arguments": { "project": 123 } } }),
        )
        .await;
        assert_eq!(bad_text["result"]["isError"], json!(true));

        let (_, bad_flag) = post_mcp(
            router.clone(),
            json!({ "jsonrpc": "2.0", "id": 8, "method": "tools/call", "params": { "name": "wrq_history", "arguments": { "project": "p", "job": "j", "configuration": "c", "complete": "yes" } } }),
        )
        .await;
        assert_eq!(bad_flag["result"]["isError"], json!(true));

        // Oversized MCP body -> 400
        let big_req = Request::builder()
            .method(Method::POST)
            .uri("/mcp")
            .body(Body::from(vec![b'a'; MAX_MCP_BODY_BYTES + 1]))
            .unwrap();
        let resp = handle_mcp(big_req, router.clone()).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // dispatch_json edge cases: JSON error, plain error, empty 200, invalid JSON 200
        let edge_router = Router::new()
            .route(
                "/err-json",
                get(|| async { (StatusCode::BAD_REQUEST, r#"{"error":"bad input"}"#) }),
            )
            .route(
                "/err-plain",
                get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "plain err") }),
            )
            .route("/empty", get(|| async { StatusCode::OK }))
            .route("/bad-json", get(|| async { "not-json" }));
        assert!(api_get(&edge_router, "/err-json", &[])
            .await
            .unwrap_err()
            .contains("bad input"));
        assert!(api_get(&edge_router, "/err-plain", &[])
            .await
            .unwrap_err()
            .contains("plain err"));
        assert_eq!(
            api_get(&edge_router, "/empty", &[]).await.unwrap(),
            json!({ "ok": true })
        );
        assert!(api_get(&edge_router, "/bad-json", &[])
            .await
            .unwrap_err()
            .contains("invalid coordinator JSON"));
    });
}
