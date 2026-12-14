use super::*;
use crate::engine::container_engine::ContainerEngine as _;
use crate::MockEngine;

#[test]
fn resolves_dogfood_arg_and_logical_instructions() {
    let recipe = "# escape=`\n\nARG BASE='wrq-job:current'\nARG OPTIONAL\nfRoM --platform=linux/amd64 `\n# comment\n ${BASE} AS first\nFROM $OPTIONAL\nFROM first\n";
    let resolved = bases(
        recipe,
        &[
            "--no-cache".into(),
            "--build-arg=OPTIONAL=localhost/alternate:dev".into(),
        ],
    );
    assert_eq!(resolved["${BASE}"], CURRENT);
    assert!(!resolved.contains_key("first"));
    assert_eq!(resolved["$OPTIONAL"], "localhost/alternate:dev");
    assert_eq!(bases("FROM \\\n wrq-job:current\n", &[])[CURRENT], CURRENT);
    assert!(!bases(
        "FROM alpine\nRUN printf '%s' \\\nFROM wrq-job:current\n",
        &[]
    )
    .contains_key(CURRENT));
}

#[test]
fn dockerfile_from_expands_ordinary_inline_args_and_defaults() {
    let recipe = "ARG NAME=alpine\nARG VERSION=3.22\nARG EMPTY\nARG STALE=old\nARG STALE=$NOT_DECLARED\nFROM ${NAME}:${STALE}\nFROM ${NAME}:${VERSION} AS first\nFROM $NAME:${EMPTY:-latest}\nFROM $NAME:${VERSION:+stable}\nFROM $NAME:${EMPTY-3.20}\nFROM $NAME:${VERSION+3.21}\nFROM $NAME:${VERSION#unsupported}\nFROM $UNKNOWN:latest\n";
    let got = bases(recipe, &[]);
    assert_eq!(
        got.into_values().collect::<std::collections::BTreeSet<_>>(),
        [
            "alpine:3.20",
            "alpine:3.21",
            "alpine:3.22",
            "alpine:latest",
            "alpine:stable"
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    );
}

#[test]
fn never_guesses_current_and_logs_a_failed_retag() {
    use std::{fs, time::Duration};
    let engine = MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let request = JobImage {
        dockerfile: root.path().join("Dockerfile"),
        configured: None,
        lock_path: root.path().join("alias.lock"),
        claims: crate::Claims::new(root.path(), "fixture"),
        options: vec![],
    };
    fs::write(&request.dockerfile, "FROM wrq-job:current\n").unwrap();
    let pin = PIN
        .lines()
        .find_map(|line| line.strip_prefix("tag="))
        .unwrap();
    let candidate = format!("localhost/wrq-job:{pin}");
    let promoted = "localhost/wrq-job:promoted";
    let empty = tempfile::tempdir().unwrap();
    for tag in [&candidate, promoted] {
        engine.image(tag, empty.path());
    }
    assert!(request
        .check(|_| Ok(()))
        .unwrap_err()
        .to_string()
        .contains("not in the image store"));
    engine
        .tag_image(&candidate, CURRENT, Duration::from_secs(1))
        .unwrap();
    request.check(|_| Ok(())).unwrap();
    // Promote a different image, then lose current before a build can observe the promotion.
    engine
        .tag_image(promoted, SELECTED, Duration::from_secs(1))
        .unwrap();
    engine
        .tag_image(SELECTED, CURRENT, Duration::from_secs(1))
        .unwrap();
    engine
        .delete_image(CURRENT, Duration::from_secs(1))
        .unwrap();
    let selected = inspect(SELECTED).unwrap().unwrap();
    request
        .claims
        .sweep_unclaimed(&selected.id, || {
            assert!(request
                .check(|_| Ok(()))
                .unwrap_err()
                .to_string()
                .contains("unsettled sweep removal"));
            assert!(inspect(CURRENT)?.is_none());
            Ok(())
        })
        .unwrap();
    engine.set_fail_tag(true);
    let mut log = Vec::new();
    assert!(request
        .check(|line| {
            log.push(line.to_owned());
            Ok(())
        })
        .unwrap_err()
        .to_string()
        .contains("tag refused"));
    assert_eq!(log.len(), 1);
    assert!(log[0].contains("ref=wrq-job:current resolved=wrq-job:current found=false error=true"));
    engine.set_fail_tag(false);
    request.check(|_| Ok(())).unwrap();
    assert_eq!(
        inspect(CURRENT).unwrap().unwrap().id,
        inspect(promoted).unwrap().unwrap().id
    );
}
