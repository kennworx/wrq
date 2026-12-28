//! Workflow review rules for jobs that can target wrq's host runners.
use serde_norway::Value;
use std::path::Path;

fn targets_wrq(labels: &Value) -> bool {
    match labels {
        Value::String(label) => label.eq_ignore_ascii_case("wrq-ci") || label.contains("${{"),
        Value::Sequence(labels) => labels.iter().any(targets_wrq),
        Value::Mapping(_) => labels.get("labels").is_some_and(targets_wrq),
        _ => false,
    }
}

fn has_event(events: &Value, name: &str) -> bool {
    match events {
        Value::String(event) => event == name,
        Value::Sequence(events) => events.iter().any(|event| event.as_str() == Some(name)),
        Value::Mapping(events) => events.contains_key(name),
        _ => false,
    }
}

fn lint(source: &str) -> Result<(), &'static str> {
    let mut workflow: Value =
        serde_norway::from_str(source).map_err(|_error| "invalid workflow YAML")?;
    workflow
        .apply_merge()
        .map_err(|_error| "invalid workflow YAML merge")?;
    let Some(jobs) = workflow.get("jobs").and_then(Value::as_mapping) else {
        return Err("missing workflow jobs");
    };
    // A reusable job can run on any runner available to its caller. Do not
    // infer a safe runner from the call site or resolve local/remote references.
    if !jobs
        .values()
        .any(|job| job.get("uses").is_some() || job.get("runs-on").is_some_and(targets_wrq))
    {
        return Ok(());
    }
    let Some(on) = workflow.get("on") else {
        return Ok(());
    };
    if has_event(on, "pull_request_target") {
        return Err("pull_request_target can target wrq-ci");
    }
    let reviewed = source
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("# wrq-ci-allow-pull-request: !"))
        .and_then(|number| number.trim_end().parse::<std::num::NonZeroU64>().ok())
        .is_some();
    if has_event(on, "pull_request") && !reviewed {
        return Err("pull_request on wrq-ci needs a reviewed allow comment");
    }
    Ok(())
}

#[test]
fn github_workflow_lint_checks_workflows() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut checked = 0;
    let mut directories = vec![root.join(".github/workflows")];
    while let Some(dir) = directories.pop() {
        for entry in dir.read_dir().unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                directories.push(path);
            } else if matches!(
                path.extension().and_then(std::ffi::OsStr::to_str),
                Some("yml" | "yaml")
            ) {
                checked += 1;
                let text = std::fs::read_to_string(&path).unwrap();
                assert_eq!(lint(&text), Ok(()), "{}", path.display());
            }
        }
    }
    assert!(checked > 0, "no workflows in .github/workflows");
}

#[test]
fn github_workflow_lint_checks_reusable_callers() {
    for called in [
        "./.github/workflows/shared.yml",
        "example/project/.github/workflows/shared.yml@v1",
    ] {
        let caller = |event| format!("on: {event}\njobs:\n  build: {{uses: {called}}}\n");
        assert_eq!(
            lint(&caller("pull_request_target")),
            Err("pull_request_target can target wrq-ci")
        );
        assert_eq!(
            lint(&caller("pull_request")),
            Err("pull_request on wrq-ci needs a reviewed allow comment")
        );
        assert_eq!(lint(&caller("push")), Ok(()));
    }
}

#[test]
fn github_workflow_lint_rejects_unsafe_triggers() {
    assert_eq!(
        lint("# wrq-ci-allow-pull-request: !42\n'on': [push, pull_request_target]\njobs:\n  build: {runs-on: [wrq-ci, cpu-1]}\n"),
        Err("pull_request_target can target wrq-ci")
    );
    assert_eq!(
        lint("on:\n  pull_request:\n    branches: [main]\njobs:\n  build:\n    runs-on: {labels: wrq-ci}\n"),
        Err("pull_request on wrq-ci needs a reviewed allow comment")
    );
    assert_eq!(
        lint("on: pull_request\njobs:\n  build: {runs-on: ubuntu-latest}\n"),
        Ok(())
    );
    assert_eq!(lint("# wrq-ci-allow-pull-request: !42\non: pull_request\njobs:\n  build: {runs-on: wrq-ci}\n"), Ok(()));
    assert_eq!(
        lint("on: pull_request\njobs:\n  build: {runs-on: '${{ matrix.label }}'}\n"),
        Err("pull_request on wrq-ci needs a reviewed allow comment")
    );
}
