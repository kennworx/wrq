//! The status contract's wire shape and document.
use wrq_api::{
    api::wrq,
    types::{QueueHold, Status},
};

#[test]
fn status_shape_and_document_match_the_contract() {
    let status = Status {
        recovering: Some(2),
        queue_hold: Some(QueueHold {
            since: "1970-01-01T00:00:00.005Z".into(),
            reason: "deploying".into(),
        }),
        version: "1".into(),
        usage: None,
        startup_fallback: Some(Some("falling back to 1.0.0".into())),
        elastic_targets: None,
        peer_queues: None,
        steal_placeholders: None,
    };
    assert_eq!(
        serde_json::to_value(status).unwrap(),
        serde_json::json!({"recovering":2,"queue_hold":{"since":"1970-01-01T00:00:00.005Z","reason":"deploying"},"version":"1","usage":null,"startup_fallback":"falling back to 1.0.0"})
    );
    let doc = wrq::document();
    assert_eq!(
        doc["paths"]["/api/v1/status"]["get"]["responses"]["200"]["content"]["application/json"]
            ["schema"],
        serde_json::json!({"$ref": "#/components/schemas/Status"})
    );
    assert_eq!(
        doc["components"]["schemas"]["Status"],
        serde_json::json!({
            "type": "object",
            "required": ["recovering", "queue_hold", "version", "usage"],
            "properties": {
                "recovering": {"type": ["integer", "null"], "format": "int64", "minimum": 0},
                "queue_hold": {"oneOf": [{"$ref": "#/components/schemas/QueueHold"}, {"type": "null"}]},
                "version": {"type": "string"},
                "usage": {"type": ["string", "null"]},
                "startup_fallback": {"type": ["string", "null"]},
                "elastic_targets": {"type": "array", "items": {"$ref": "#/components/schemas/ElasticGroupTarget"}},
                "peer_queues": {"type": "array", "items": {"$ref": "#/components/schemas/PeerQueueView"}},
                "steal_placeholders": {"type": "array", "items": {"$ref": "#/components/schemas/StealPlaceholderView"}}
            }
        })
    );
    for field in ["recovering", "queue_hold", "usage"] {
        let mut value = serde_json::json!({"recovering": null, "queue_hold": null, "version": "1", "usage": null});
        serde_json::from_value::<Status>(value.clone()).unwrap();
        value.as_object_mut().unwrap().remove(field);
        serde_json::from_value::<Status>(value).unwrap_err();
    }
}
