//! Script-level checks of the Docker label scheme (`GLOSSARY.md`, "wrq labels"): they read the
//! scripts of `just/` and `docker/` and need no Docker.
#![expect(
    clippy::unwrap_used,
    reason = "fixture failures identify their call site"
)]
use std::{fs, path::Path};

/// The shared cache volumes of the Docker host: other tenants use them too, so wrq creates them by
/// name when missing and never labels them (`just/README.md`).
const SHARED_CACHES: [&str; 2] = ["cargo-registry", "sccache"];

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// Every shell script of `dir`, below `just/` and `docker/`, with its logical lines: a backslash
/// continuation is joined to the line it continues, and comment lines are dropped. Fakes of Docker
/// and the tests that run them are scripts that create nothing.
fn scripts(dir: &str) -> Vec<(String, Vec<String>)> {
    let mut found = Vec::new();
    let mut pending = vec![Path::new(ROOT).join(dir)];
    while let Some(path) = pending.pop() {
        if path.is_dir() {
            if path
                .file_name()
                .is_some_and(|name| name == "ci-output-cases")
            {
                continue;
            }
            pending.extend(
                fs::read_dir(&path)
                    .unwrap()
                    .map(|entry| entry.unwrap().path()),
            );
        } else if path.extension().is_some_and(|ext| ext == "sh")
            && !path.to_string_lossy().ends_with("-test.sh")
            && !path.to_string_lossy().ends_with("-test-docker.sh")
        {
            let mut lines: Vec<String> = Vec::new();
            let mut joined = String::new();
            for line in fs::read_to_string(&path).unwrap().lines() {
                joined.push_str(line.trim_start());
                if let Some(stem) = joined.strip_suffix('\\') {
                    joined = format!("{stem} ");
                } else {
                    lines.push(std::mem::take(&mut joined));
                }
            }
            lines.retain(|line| !line.starts_with('#'));
            found.push((
                path.strip_prefix(ROOT).unwrap().display().to_string(),
                lines,
            ));
        }
    }
    found.sort();
    found
}

/// The verbs that create something on a Docker host: `build`, `create`, `run`, `volume create` and
/// `network create`, written as a call of the Docker client (`docker`, `"${docker[@]}"`,
/// `docker_local`) or, in the CI shim, as the real client with a verb in a variable.
fn creates(line: &str) -> bool {
    let words: Vec<&str> = line.split_whitespace().collect();
    if matches!(words.first(), Some(&("echo" | "printf"))) {
        return false;
    }
    words.iter().enumerate().any(|(at, word)| {
        let client = matches!(
            *word,
            "docker" | "\"${docker[@]}\"" | "docker_local" | "\"$real\""
        );
        let mut rest = words.iter().skip(at + 1).copied();
        let next = if client && rest.clone().next() == Some("--context") {
            rest.nth(2)
        } else {
            rest.next()
        };
        client
            && match next {
                Some("build" | "create" | "run" | "\"$verb\"") => true,
                Some("volume" | "network" | "\"$kind\"") => {
                    rest.next().is_some_and(|word| word == "create")
                }
                _ => false,
            }
    })
}

#[test]
fn every_creating_script_passes_the_wrq_labels() {
    let mut creating = 0;
    let mut missing = Vec::new();
    for (name, lines) in scripts("just").into_iter().chain(scripts("docker")) {
        for line in lines.iter().filter(|line| creates(line)) {
            creating += 1;
            let allowed = SHARED_CACHES
                .iter()
                .any(|volume| line.ends_with(&format!("volume create {volume} >/dev/null")));
            if !allowed && !managed_label(&name, line) {
                missing.push(format!("{name}: {line}"));
            }
        }
    }
    assert!(
        creating >= 10,
        "the scan found only {creating} creating calls"
    );
    assert!(
        missing.is_empty(),
        "no wrq.managed=true:\n{}",
        missing.join("\n")
    );
}

/// Image build recipes share their label arguments; verify both the call and the helper.
fn managed_label(script: &str, line: &str) -> bool {
    if line.contains("wrq.managed=true") {
        return true;
    }
    let shared = [
        "just/scripts/ci-run.sh",
        "just/scripts/tla-image.sh",
        "just/scripts/quint-image.sh",
        "just/scripts/runner.sh",
    ];
    shared.contains(&script)
        && line.contains("\"${image_label_args[@]}\"")
        && fs::read_to_string(Path::new(ROOT).join(script))
            .unwrap()
            .contains(". just/scripts/image-version.sh")
        && fs::read_to_string(Path::new(ROOT).join("just/scripts/image-version.sh"))
            .unwrap()
            .contains("--label wrq.managed=true")
}

#[test]
fn image_script_does_not_create_volumes() {
    let (_, lines) = scripts("just")
        .into_iter()
        .find(|(name, _)| name == "just/scripts/ci-run.sh")
        .unwrap();
    assert!(!lines
        .iter()
        .any(|line| creates(line) && line.contains("volume create")));
}

/// The scripts that build a pinned image: the tag is the image's identity, so `wrq.pin` carries it.
#[test]
fn pinned_images_carry_their_pin_label() {
    for (script, pin) in [
        ("just/scripts/ci-run.sh", "wrq.pin=$tag"),
        ("just/scripts/tla-image.sh", "wrq.pin=$tag"),
        ("just/scripts/quint-image.sh", "wrq.pin=$tag"),
        ("just/scripts/runner.sh", "wrq.pin=$tag"),
    ] {
        let (_, lines) = scripts("just")
            .into_iter()
            .find(|(name, _)| name == script)
            .unwrap();
        let builds: Vec<&String> = lines
            .iter()
            .filter(|line| creates(line) && line.contains(" build "))
            .collect();
        assert_eq!(builds.len(), 1, "{script}: {builds:?}");
        for build in builds {
            let pin = if build.contains("docker/job.Dockerfile") {
                "wrq.pin=$tag\""
            } else {
                pin
            };
            assert!(
                managed_label(script, build),
                "{script}: no managed label in {build}"
            );
            for label in [
                "wrq.created=",
                &format!("wrq.component={}", component(script)),
                pin,
            ] {
                assert!(build.contains(label), "{script}: no `{label}` in {build}");
            }
        }
    }
}

fn component(script: &str) -> &'static str {
    match script {
        "just/scripts/ci-run.sh" => "ci-image",
        "just/scripts/tla-image.sh" => "tla-image",
        "just/scripts/quint-image.sh" => "quint-image",
        _ => "runner-image",
    }
}

/// Whether a script line removes, kills or stops a Docker object: a call of the Docker client with
/// `rm`, `stop`, `kill`, `rmi`, `prune` or `down`, directly or after an object kind (`image rm`,
/// `"$kind" rm`).
fn removes(line: &str) -> bool {
    let words: Vec<&str> = line.split_whitespace().collect();
    words.iter().enumerate().any(|(at, word)| {
        let client = matches!(
            *word,
            "docker" | "\"${docker[@]}\"" | "docker_local" | "docker-real" | "\"$real\""
        );
        let mut rest = words.iter().skip(at + 1).copied();
        let mut next = rest.next();
        if client && next == Some("--context") {
            next = rest.nth(1);
        }
        let verb = |word: Option<&str>| {
            matches!(
                word,
                Some("rm" | "stop" | "kill" | "rmi" | "prune" | "down")
            )
        };
        client
            && (verb(next)
                || (matches!(
                    next,
                    Some("container" | "image" | "volume" | "network" | "system" | "\"$kind\"")
                ) && verb(rest.next())))
    })
}

/// Every script that removes a Docker object, with the owner label it checks on the inspected
/// object. A script that removes and is not listed here, or one that lists a label it does not use,
/// fails: a new removal gets an owner label before it gets in.
const REMOVERS: [(&str, &str); 7] = [
    ("just/scripts/ci-clean.sh", "wrq.ci.run"),
    ("just/scripts/ci-leaks.sh", "wrq.ci.run"),
    ("just/scripts/dev.sh", "wrq.dev.run"),
    ("just/scripts/docker-clean.sh", "wrq.managed"),
    ("just/scripts/quint-image.sh", "wrq.quint.build"),
    ("just/scripts/runner.sh", "wrq.runner"),
    ("just/scripts/tla-image.sh", "wrq.tla.build"),
];

#[test]
fn every_removal_in_a_script_checks_an_owner_label() {
    let mut removing = Vec::new();
    for (name, lines) in scripts("just").into_iter().chain(scripts("docker")) {
        if !lines.iter().any(|line| removes(line)) {
            continue;
        }
        let owner = REMOVERS
            .iter()
            .find(|(script, _)| *script == name)
            .map(|(_, label)| *label);
        let Some(owner) = owner else {
            panic!("{name} removes a Docker object and names no owner label; add it to REMOVERS once it checks one");
        };
        // The owner label is used in code (comments are dropped), beside an inspect of the object.
        assert!(
            lines.iter().any(|line| line.contains(owner)),
            "{name} never uses {owner}"
        );
        assert!(
            lines.iter().any(|line| line.contains("inspect")),
            "{name} removes without inspecting the object's labels"
        );
        removing.push(name);
    }
    let listed: Vec<&str> = REMOVERS.iter().map(|(name, _)| *name).collect();
    assert_eq!(removing, listed, "REMOVERS and the removing scripts differ");
    // docker-clean verifies `wrq.managed` in its plan, a jq file the scan does not read.
    let plan = fs::read_to_string(Path::new(ROOT).join("just/lib/docker-clean.jq")).unwrap();
    assert!(plan.contains("labels[\"wrq.managed\"] == \"true\""));
}

#[test]
fn the_removal_scan_sees_the_forms_the_scripts_use() {
    for line in [
        "\"${docker[@]}\" \"$kind\" rm --force $ids >/dev/null 2>&1 || true",
        "docker_local image rm -f \"$2\"",
        "docker --context pve stop --time -1 \"$id\"",
        "if [ \"$a\" != \"$b\" ]; then \"${docker[@]}\" image rm \"$id\" >/dev/null 2>&1 || true; fi",
    ] {
        assert!(removes(line), "{line}");
    }
    for line in [
        "\"${docker[@]}\" \"$kind\" inspect \"$id\"",
        "rm -f \"$config\"",
        "\"${docker[@]}\" run --rm -i --label wrq.managed=true",
        "\"${docker[@]}\" compose -p x run --build",
    ] {
        assert!(!removes(line), "{line}");
    }
}

/// The runner image sets its own OCI `source`, so the Rust base image's one (a `rust-lang`
/// repository) cannot show through; `just runner-image` also refuses an image that still has it.
#[test]
fn the_runner_image_names_wrqs_repository_not_the_base_images() {
    let dockerfile = fs::read_to_string(Path::new(ROOT).join("docker/runner.Dockerfile")).unwrap();
    let last_stage = dockerfile.rsplit("\nFROM ").next().unwrap();
    assert!(
        last_stage.contains("org.opencontainers.image.source=\"https://github.com/kennworx/wrq\"")
    );
    assert!(!dockerfile.contains("rust-lang"));
    let script = fs::read_to_string(Path::new(ROOT).join("just/scripts/runner.sh")).unwrap();
    assert!(script.contains("*rust-lang*)"));
}
