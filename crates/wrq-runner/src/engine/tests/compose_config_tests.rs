use crate::compose_config::Config;
use std::{collections::BTreeSet, path::Path};

#[test]
fn exact_image_roster_rejects_inputs_not_proven_by_container_inspection() {
    let services = BTreeSet::from(["job".into()]);
    for fields in [
        serde_json::json!({"provider":{"type":"external"}}),
        serde_json::json!({"volumes":[{"type":"image"}]}),
        serde_json::json!({"deploy":{"replicas":2}}),
        serde_json::json!({"scale":0}),
        serde_json::json!({"use_api_socket":true}),
    ] {
        let mut service = serde_json::json!({"image":"base:1"});
        service
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let config: Config =
            serde_json::from_value(serde_json::json!({"services":{"job":service}})).unwrap();
        assert!(!config.exact_image_roster(&services));
    }
    let config: Config = serde_json::from_value(serde_json::json!({
        "services": {"job": {"image": "base:1", "volumes": [{"type": "volume"}]}},
        "volumes": {"mount": {"driver": "delegated"}},
    }))
    .unwrap();
    assert!(!config.exact_image_roster(&services));
}

#[test]
fn image_use_references_respect_resolved_build_args_and_stages() {
    let config: Config = serde_json::from_value(serde_json::json!({"services": {
        "job": {
            "image": "localhost/run:latest",
            "build": {
                "dockerfile_inline": "ARG BASE=default:1\nFROM ${BASE} AS compile\nFROM compile\nFROM scratch\n",
                "args": {"BASE": "private-registry/base:2"}
            }
        },
        "db": {"image": "db:1"}
    }})).unwrap();
    assert_eq!(
        config.base_references(Path::new("/work"), true, None),
        BTreeSet::from(["db:1".into(), "private-registry/base:2".into()])
    );
    assert_eq!(
        config.base_references(Path::new("/work"), false, None),
        BTreeSet::from(["db:1".into(), "localhost/run:latest".into()])
    );
}

// r[verify jobs.bind-sources]
#[test]
fn resolved_mount_validation_checks_paths_and_only_started_services() {
    let started = BTreeSet::from(["job".into()]);
    for (mounts, accepted) in [
        (serde_json::json!([]), true),
        (
            serde_json::json!([{"type":"volume", "source":"/work/cache"}]),
            true,
        ),
        (serde_json::json!([{"type":"tmpfs"}]), true),
        (
            serde_json::json!([{"type":"bind", "source":"/run/socket"}]),
            true,
        ),
        (
            serde_json::json!([{"type":"bind", "source":"/workshop/cache"}]),
            true,
        ),
        (
            serde_json::json!([{"type":"bind", "source":"/run/$literal"}]),
            true,
        ),
        (
            serde_json::json!([{"type":"bind", "source":"/work"}]),
            false,
        ),
        (
            serde_json::json!([{"type":"bind", "source":"/work/$literal"}]),
            false,
        ),
        (
            serde_json::json!([{"type":"bind", "source":"/other/../work/./src"}]),
            false,
        ),
        (
            serde_json::json!([{"type":"bind", "source":"relative"}]),
            false,
        ),
    ] {
        let config: Config = serde_json::from_value(serde_json::json!({"services": {
            "job": {"volumes": mounts},
            "unused": {"volumes": [{"type":"bind", "source":"/work"}]}
        }}))
        .unwrap();
        let result = config.check_mounts(Path::new("/work"), &started);
        assert_eq!(result.is_ok(), accepted, "{mounts}: {result:?}");
    }
    let empty: Config = serde_json::from_str(r#"{"services":{}}"#).unwrap();
    assert!(empty
        .check_mounts(Path::new("/work"), &started)
        .unwrap_err()
        .to_string()
        .contains("job"));
    for text in [
        "{}",
        r#"{"services":{"job":{"volumes":[{"type":"bind"}]}}}"#,
    ] {
        assert!(serde_json::from_str::<Config>(text).is_err());
    }
}
