//! The draft peer wire format, without a network or credentials.
#![allow(
    clippy::unreachable,
    clippy::unwrap_used,
    reason = "invalid wire fixtures fail the test"
)]

use serde_json::{json, Value};
use wrq_api::peer::{
    client::peer as api,
    irpc::{
        peer::{self as wire, Protocol},
        Reply, Wire,
    },
};

// The fake exchanges only postcard bytes, never the caller's Rust values.
fn exchange<A, R>(
    ordinal: u8,
    call: &Protocol,
    receive: impl FnOnce(Protocol) -> Reply<A, R>,
) -> Reply<A, R>
where
    A: serde::Serialize + serde::de::DeserializeOwned,
    R: serde::Serialize + serde::de::DeserializeOwned,
{
    let mut request_buf = [0; 4096];
    let request = postcard::to_slice(call, &mut request_buf).unwrap();
    assert_eq!(request.first(), Some(&ordinal), "ALPN v1 operation moved");
    let reply = receive(postcard::from_bytes(request).unwrap());
    let mut reply_buf = [0; 4096];
    postcard::from_bytes(postcard::to_slice(&reply, &mut reply_buf).unwrap()).unwrap()
}

macro_rules! message {
    ($test:ident, $op:ident, $variant:ident, $ordinal:literal, $request:expr, $side:ident, $ty:ident, $reply:expr) => {
        #[test]
        fn $test() {
            let request: Value = $request;
            let reply: Value = $reply;
            let call = Protocol::$variant(wire::$variant(
                Wire(api::$op::Request {
                    body: serde_json::from_value(request.clone()).unwrap(),
                }),
                stringify!($op).to_owned(),
            ));
            let actual = exchange($ordinal, &call, |decoded| {
                let Protocol::$variant(wire::$variant(Wire(decoded), operation)) = decoded else {
                    unreachable!("wrong operation");
                };
                assert_eq!(operation, stringify!($op));
                assert_eq!(serde_json::to_value(decoded.body).unwrap(), request);
                Reply::<api::$op::Answer, api::$op::Refusal>::$side(Wire(
                    serde_json::from_value::<api::$op::$ty>(reply.clone()).unwrap(),
                ))
            });
            let Reply::$side(Wire(decoded)) = actual else {
                unreachable!("wrong reply side");
            };
            assert_eq!(serde_json::to_value(decoded).unwrap(), reply);
        }
    };
}

fn offer(sequence: u64) -> Value {
    json!({
        "attempt": attempt(),
        "grant": grant(sequence),
        "kind": "tla",
        "size": "small",
        "platform": "linux/amd64",
        "cpus": 4,
        "memory_mib": 10_240,
        "archive_hash": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "source": {
            "project_selector": "project-17",
            "job_selector": "job-31",
            "privileged": false,
            "forge": {"forge": "forge.example", "repository": "examples/ci", "actor": "submitter", "branch": "main", "event": "push", "ref": "refs/heads/main"}
        }
    })
}

fn attempt() -> Value {
    json!({"attempt_id": "attempt-7", "lease_id": "lease-2"})
}

fn grant(sequence: u64) -> Value {
    json!({"sequence": sequence, "expires_at_ms": 1_700_000_060_000_u64 + 15_000 * (sequence - 1)})
}

message!(
    peer_wire_claim,
    claim,
    Claim,
    1,
    json!({"entry_id": "e1", "placeholder_id": "ph-1"}),
    Answer,
    Answer,
    json!({"granted": true, "claim_id": "claim-1"})
);
message!(
    peer_wire_complete,
    complete,
    Complete,
    2,
    json!({
        "attempt": attempt(),
        "grant": grant(2),
        "outcome": "passed",
        "exit_code": 0,
        "log_blob_hash": "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
        "log_blob_bytes": 128
    }),
    Answer,
    Answer,
    json!({"status": "accepted"})
);
message!(
    peer_wire_queue_sync,
    queue_sync,
    QueueSync,
    5,
    json!({
        "seq": 1,
        "kind": "snapshot",
        "entries": [{
            "entry_id": "e1",
            "project": "https://github.com/martynovs/wrq",
            "job_name": "gate",
            "branch": "main",
            "kind": "container",
            "platform": "linux/amd64",
            "cpus": 4,
            "memory_mib": 4096,
            "timeout_secs": 1800,
            "wait_secs": 20
        }],
        "removed_entry_ids": []
    }),
    Answer,
    Answer,
    json!({"applied_seq": 1, "needs_snapshot": false})
);
message!(
    peer_wire_accept,
    offer,
    Offer,
    3,
    offer(1),
    Answer,
    Answer,
    json!({"host_id": "host-3", "grant": grant(1)})
);
message!(
    peer_wire_refreshed_offer,
    offer,
    Offer,
    3,
    offer(2),
    Answer,
    Answer,
    json!({"host_id": "host-3", "grant": grant(2)})
);
message!(
    peer_wire_refuse,
    offer,
    Offer,
    3,
    offer(2),
    Refused,
    Refusal,
    json!({"Status409": {"reason": "policy", "decision_grant": grant(1)}})
);
message!(
    peer_wire_expired_offer,
    offer,
    Offer,
    3,
    offer(2),
    Refused,
    Refusal,
    json!({"Status409": {"reason": "stale_lease"}})
);
message!(
    peer_wire_renew,
    renew,
    Renew,
    6,
    json!({"attempt": attempt(), "grant": grant(2)}),
    Answer,
    Answer,
    grant(2)
);
message!(
    peer_wire_stale_renewal,
    renew,
    Renew,
    6,
    json!({"attempt": attempt(), "grant": grant(1)}),
    Refused,
    Refusal,
    json!({"Status409": {"reason": "stale_lease"}})
);
message!(
    peer_wire_status,
    status,
    Status,
    7,
    attempt(),
    Answer,
    Answer,
    json!({"state": "running", "grant": grant(2)})
);
message!(
    peer_wire_outcome,
    status,
    Status,
    7,
    attempt(),
    Answer,
    Answer,
    json!({"state": "finished", "outcome": "unexpected", "grant": grant(2)})
);
message!(
    peer_wire_lost,
    status,
    Status,
    7,
    attempt(),
    Answer,
    Answer,
    json!({"state": "lost", "grant": grant(2)})
);
message!(
    peer_wire_unknown_attempt,
    status,
    Status,
    7,
    attempt(),
    Refused,
    Refusal,
    json!({"Status409": {"reason": "unknown_attempt"}})
);
message!(
    peer_wire_cancel,
    cancel,
    Cancel,
    0,
    attempt(),
    Answer,
    Answer,
    json!({"state": "cancelling", "grant": grant(2)})
);
message!(
    peer_wire_stale_cancel,
    cancel,
    Cancel,
    0,
    attempt(),
    Refused,
    Refusal,
    json!({"Status409": {"reason": "stale_lease"}})
);
message!(
    peer_wire_policy,
    policy,
    Policy,
    4,
    json!({}),
    Answer,
    Answer,
    json!({"kinds": ["tla", "container"], "platforms": ["linux/amd64"], "max_cpus": 8, "max_memory_mib": 20_480, "forge_jobs": false, "privileged": false})
);
