//! Shared image build operations on fake Docker.
#![allow(clippy::unwrap_used, reason = "test fixture failures should panic")]

use std::{
    fs,
    path::Path,
    thread,
    time::{Duration, Instant},
};
use wrq_core::BuildQuota;
use wrq_runner::{BuildInputs, BuildReadiness, MockEngine, MockEngineGuard, Runner, RunnerConfig};

fn tree(path: &Path) -> wrq_core::ContainerJob {
    fs::write(path.join("Dockerfile"), "FROM alpine\n").unwrap();
    fs::write(path.join("compose.yml"), "services:\n  job:\n    build:\n      context: .\n      args:\n        VALUE: ${WRQ_JOB_ID}\n        PROJECT: ${COMPOSE_PROJECT_NAME}\n      target: test\n      network: none\n      isolation: default\n      pull: true\n      no_cache: true\n      extra_hosts: [local.test=127.0.0.1]\n      labels: {image.test: checked}\n  unrelated:\n    build: .\n").unwrap();
    wrq_core::JobFile::parse("[jobs.check]\nkind = 'container'\ncompose = 'compose.yml'\nservice = 'job'\ncpus = 1\nmemory = '1GiB'\ntimeout = '1m'\n").unwrap().job("check").unwrap().clone()
}

const NAMED_JOB: &str = "[images.checker]\ndockerfile = 'Base.Dockerfile'\n[jobs.check]\nkind = 'container'\ncompose = 'compose.yml'\nservice = 'job'\ncpus = 1\nmemory = '1GiB'\ntimeout = '1m'\nimage = 'checker'\ntools = false\n";

// r[verify jobs.image-declaration]
// r[verify jobs.image-version]
// r[verify jobs.image-sources]
#[test]
fn named_image_versions_only_the_declared_inputs() {
    let source = tempfile::tempdir().unwrap();
    let root = source.path();
    let job_file = wrq_core::JobFile::parse(NAMED_JOB).unwrap();
    let job = job_file.job("check").unwrap();
    assert!(!job.tools);
    let unknown = NAMED_JOB.replace("image = 'checker'", "image = 'unknown'");
    assert!(wrq_core::JobFile::parse(&unknown)
        .unwrap_err()
        .to_string()
        .contains("unknown image `unknown`"));

    for (declaration, diagnostic) in [
        (
            NAMED_JOB.replace("Base.Dockerfile", "../Dockerfile"),
            "within the job tree",
        ),
        (
            NAMED_JOB.replace("checker", "Checker"),
            "invalid image name",
        ),
    ] {
        assert!(wrq_core::JobFile::parse(&declaration)
            .unwrap_err()
            .to_string()
            .contains(diagnostic));
    }

    let inputs = || BuildInputs::declared(root, job).unwrap();
    assert!(BuildInputs::declared(root, job)
        .unwrap_err()
        .to_string()
        .contains("Base.Dockerfile"));
    let recipe = "FROM alpine AS base\nARG LEAN=4.35\nCOPY --chown=1000 --chmod=755 \\\n  [\"input files\", \"/opt\"]\nCOPY --from=base /other /other\nADD https://a.invalid/archive /archive\n";
    fs::write(root.join("Base.Dockerfile"), recipe).unwrap();
    fs::create_dir(root.join("input files")).unwrap();
    fs::write(root.join("input files/pin"), "one").unwrap();
    let original = inputs().unwrap().image("test");
    assert!(original.starts_with("localhost/checker:"));
    fs::write(root.join("unrelated"), "ignored").unwrap();
    assert_eq!(inputs().unwrap().image("test"), original);
    fs::write(root.join("input files/pin"), "two").unwrap();
    let changed = inputs().unwrap().image("test");
    assert_ne!(changed, original);
    fs::write(root.join("Base.Dockerfile"), recipe.replace("4.35", "4.36")).unwrap();
    assert_ne!(inputs().unwrap().image("test"), changed);
    std::os::unix::fs::symlink("unrelated", root.join("alias")).unwrap();
    for source in [
        "alias",
        "*.txt",
        "$SOURCE",
        "${SOURCE}",
        "<<EOF",
        "../outside",
        "missing",
    ] {
        fs::write(
            root.join("Base.Dockerfile"),
            format!("FROM alpine\nCOPY {source} /dest\n"),
        )
        .unwrap();
        let error = BuildInputs::declared(root, job).unwrap_err().to_string();
        assert!(error.contains("Base.Dockerfile:2"), "{error}");
    }
}

// r[verify jobs.image-ignore]
#[test]
fn named_image_versions_the_uploaded_directory_without_ignore_controls() {
    let source = tempfile::tempdir().unwrap();
    let root = source.path();
    let file = wrq_core::JobFile::parse(NAMED_JOB).unwrap();
    let job = file.job("check").unwrap();
    let recipe = root.join("Base.Dockerfile");
    fs::write(&recipe, "FROM alpine\nCOPY . /app\n").unwrap();
    fs::write(root.join("a"), "a").unwrap();
    fs::write(root.join("b"), "b").unwrap();
    let version = || {
        BuildInputs::declared(root, job)
            .unwrap()
            .unwrap()
            .image("test")
    };
    let before = version();
    for (path, rule) in [
        (".dockerignore", "a\n"),
        (".containerignore", "b\n"),
        ("Base.Dockerfile.dockerignore", "a\n"),
    ] {
        fs::write(root.join(path), rule).unwrap();
        assert_eq!(version(), before);
    }
    fs::write(root.join(".dockerignore"), "b\n").unwrap();
    assert_eq!(version(), before);
    fs::write(&recipe, "FROM alpine\nCOPY .dockerignore /app\n").unwrap();
    assert!(BuildInputs::declared(root, job).unwrap_err().to_string().contains("Base.Dockerfile:2: COPY/ADD source `.dockerignore`: build context ignore controls are not image inputs"));
}

// r[verify jobs.image-version]
#[test]
fn named_image_hashes_local_inputs_of_multistage_onbuild_triggers() {
    let source = tempfile::tempdir().unwrap();
    let root = source.path();
    let file = wrq_core::JobFile::parse(NAMED_JOB).unwrap();
    let job = file.job("check").unwrap();
    fs::write(root.join("Base.Dockerfile"), "FROM alpine AS seed\nONBUILD COPY input /input\nONBUILD ADD [\"archive\",\"/archive\"]\nFROM seed\n").unwrap();
    for name in ["input", "archive"] {
        fs::write(root.join(name), "one").unwrap();
    }
    let version = || {
        BuildInputs::declared(root, job)
            .unwrap()
            .unwrap()
            .image("test")
    };
    for name in ["input", "archive"] {
        let before = version();
        fs::write(root.join(name), "two").unwrap();
        assert_ne!(version(), before, "ONBUILD input {name}");
    }
}

#[test]
fn image_build_resolves_and_keys_inputs_not_the_tree_location() {
    let docker = MockEngine::install();
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    let job = tree(first.path());
    tree(second.path());
    let resolve = |root: &Path, id: &str, project: &str| {
        BuildInputs::resolve(root, &job, id, project)
            .unwrap()
            .remove("job")
            .unwrap()
    };
    let inputs = resolve(first.path(), "a", "same-project");
    assert_eq!(
        inputs.key(),
        resolve(second.path(), "a", "same-project").key()
    );
    assert_ne!(
        inputs.key(),
        resolve(first.path(), "a", "other-project").key()
    );
    docker.image(&inputs.image("test"), first.path());
    assert!(inputs.image_exists("test").unwrap());
    assert_eq!(
        docker.docker(&["image", "rm", &inputs.image("test")]).code,
        0
    );
    assert_ne!(
        inputs.key(),
        resolve(first.path(), "b", "same-project").key()
    );
    fs::write(first.path().join("Dockerfile"), "FROM busybox\n").unwrap();
    assert_ne!(
        inputs.key(),
        resolve(first.path(), "a", "same-project").key()
    );
}

#[test]
fn image_build_resolves_default_recipe_and_rejects_invalid_inputs() {
    use std::os::unix::{
        fs::{symlink, PermissionsExt},
        net::UnixListener,
    };
    let bin = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let root = source.path().join("tree");
    fs::create_dir(&root).unwrap();
    let job = tree(&root);
    let model = source.path().join("model.json");
    let executable = bin.path().join("docker");
    fs::write(
        &executable,
        format!("#!/bin/sh\ncat '{}'\n", model.display()),
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("WRQ_CONTAINER_SOCKET", "");
    let prior_path = std::env::var_os("PATH").unwrap_or_default();
    std::env::set_var(
        "PATH",
        std::env::join_paths(
            std::iter::once(bin.path().to_path_buf()).chain(std::env::split_paths(&prior_path)),
        )
        .unwrap(),
    );
    let resolve = || BuildInputs::resolve(&root, &job, "job-1", "wrq-job-1");
    let set = |build: serde_json::Value| {
        fs::write(
            &model,
            serde_json::json!({"services": {"job": {"build": build}, "db": {"image": "alpine"}}})
                .to_string(),
        )
        .unwrap();
    };
    let key = || resolve().unwrap().remove("job").unwrap().key().to_owned();
    let root = root.canonicalize().unwrap();
    set(serde_json::json!({"context": root}));
    assert_eq!(resolve().unwrap().len(), 1);
    let default = key();
    set(serde_json::json!({"context": root, "dockerfile": "Dockerfile"}));
    assert_eq!(key(), default);
    for option in [
        serde_json::json!({"target":"test"}),
        serde_json::json!({"network":"none"}),
        serde_json::json!({"isolation":"default"}),
        serde_json::json!({"no_cache":true}),
        serde_json::json!({"pull":true}),
        serde_json::json!({"extra_hosts":["local.test=::1"]}),
        serde_json::json!({"labels":{"image.test":"checked"}}),
    ] {
        let mut build = option;
        build["context"] = serde_json::json!(root);
        set(build);
        assert_ne!(key(), default);
    }
    for (name, value, expected) in [
        (
            "tags",
            serde_json::json!(["alias:latest"]),
            "unsupported image build option `tags`",
        ),
        (
            "args",
            serde_json::json!({"MISSING":null}),
            "unresolved image build argument `MISSING`",
        ),
        (
            "labels",
            serde_json::json!({"wrq.created":"0"}),
            "reserved image build label `wrq.created`",
        ),
    ] {
        let mut build = serde_json::json!({"context": root});
        build[name] = value;
        set(build);
        assert!(matches!(resolve(), Err(error) if error.to_string().contains(expected)));
    }
    set(serde_json::json!({"context": root}));
    let link = root.join("fixture-link");
    symlink("Dockerfile", &link).unwrap();
    assert_ne!(key(), default);
    let _listener = UnixListener::bind(root.join("fixture-entry")).unwrap();
    assert!(
        matches!(resolve(), Err(wrq_runner::Error::Io(error)) if error.to_string().contains("unsupported build context entry"))
    );
    set(serde_json::json!({"context": root, "dockerfile": "Missing"}));
    assert!(
        matches!(resolve(), Err(wrq_runner::Error::Io(error)) if error.kind() == std::io::ErrorKind::NotFound)
    );
    fs::write(source.path().join("Dockerfile"), "FROM alpine\n").unwrap();
    set(serde_json::json!({"context": source.path().canonicalize().unwrap()}));
    assert!(
        matches!(resolve(), Err(wrq_runner::Error::Invalid(message)) if message.contains("within the job tree"))
    );
    fs::remove_file(model).unwrap();
    assert!(
        matches!(resolve(), Err(wrq_runner::Error::Docker(message)) if message.contains("compose config failed"))
    );
}

#[test]
fn image_build_maintenance_skips_sweep_for_an_unreadable_attempt() {
    let _fake = MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let runner = Runner::open(root.path().to_path_buf(), RunnerConfig::default()).unwrap();
    runner.maintain().unwrap();
    let attempt = runner.directory("broken-attempt");
    std::os::unix::fs::symlink(root.path().join("absent"), &attempt).unwrap();
    runner.maintain().unwrap();
    assert!(attempt.symlink_metadata().unwrap().file_type().is_symlink());
    fs::remove_file(attempt).unwrap();
    let attempt = runner.directory("unreadable-attempt");
    fs::create_dir_all(attempt.join("unreadable-error.sqlite")).unwrap();
    runner.maintain().unwrap();
    assert!(attempt.is_dir());
}

#[test]
fn image_build_readiness_uses_daemon_platform_and_keyed_proxy_args() {
    use std::os::unix::fs::PermissionsExt;
    let scratch = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let job = tree(source.path());
    let compose = source.path().join("compose.yml");
    let text = fs::read_to_string(&compose).unwrap();
    fs::write(
        &compose,
        text.replace(
            "args:\n",
            "args:\n        HTTP_PROXY: proxy-from-compose\n        HTTPS_PROXY: ''\n",
        ),
    )
    .unwrap();
    let bin = scratch.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let executable = bin.join("docker");
    let state = scratch.path().display();
    fs::write(&executable, format!(r#"#!/bin/sh
case "$1 $2" in
'image inspect')
    if [ -f '{state}/image' ] && [ "$(cat '{state}/image')" = "$3" ]; then exit 0; fi
    echo 'no such image' >&2; exit 1 ;;
esac
if [ "$1" != build ]; then exit 1; fi
[ -z "$DOCKER_DEFAULT_PLATFORM" ] || {{ echo 'implicit platform'; exit 1; }}
for arg in HTTP_PROXY=proxy-from-compose HTTPS_PROXY=; do
    case " $* " in *" --build-arg=$arg "*) ;; *) echo "missing explicit proxy arg: $arg"; exit 1 ;; esac
 done
case " $* " in *' --build-arg=NO_PROXY='*) echo 'overrode Dockerfile default'; exit 1 ;; esac
jq -e '.currentContext == "fixture" and .proxies == null' "$DOCKER_CONFIG/config.json" >/dev/null || exit 1
[ -f "$DOCKER_CONFIG/contexts/fixture" ] || exit 1
if [ "$DOCKER_TLS_VERIFY" = 1 ]; then
    [ "$DOCKER_HOST" = tcp://fixture.invalid:2376 ] || exit 1
    for file in ca.pem cert.pem key.pem; do
        [ "$(cat "${{DOCKER_CERT_PATH:-$DOCKER_CONFIG}}/$file")" = "$file" ] || {{ echo "missing fallback TLS file $file"; exit 1; }}
    done
fi
while [ "$1" != --tag ]; do shift; done
printf '%s' "$2" > '{state}/image'
"#)).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("WRQ_CONTAINER_SOCKET", "");
    let prior_path = std::env::var_os("PATH").unwrap_or_default();
    std::env::set_var(
        "PATH",
        std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&prior_path)))
            .unwrap(),
    );
    // nextest isolates each test in its own process; change the default only outside the build.
    std::env::set_var("DOCKER_DEFAULT_PLATFORM", "linux/arm64");
    let config = scratch.path().join("client");
    fs::create_dir_all(config.join("contexts")).unwrap();
    fs::write(config.join("contexts/fixture"), "").unwrap();
    let write_proxy = |proxy: &str| {
        fs::write(config.join("config.json"), serde_json::json!({"currentContext":"fixture", "proxies": {"default": {"noProxy":proxy}}}).to_string()).unwrap();
    };
    write_proxy("implicit-one");
    std::env::set_var("DOCKER_CONFIG", &config);
    let resolve = || {
        let _mock = MockEngine::install();
        BuildInputs::resolve(source.path(), &job, "same", "same-project")
            .unwrap()
            .remove("job")
            .unwrap()
    };
    let before = resolve();
    assert!(!before.image_exists("test").unwrap());
    let builds = wrq_runner::Builds::new(scratch.path(), "test", 512);
    // With DOCKER_HOST set, Docker uses the default context despite currentContext.
    std::env::remove_var("DOCKER_CONTEXT");
    std::env::remove_var("DOCKER_CERT_PATH");
    std::env::set_var("DOCKER_HOST", "tcp://fixture.invalid:2376");
    std::env::set_var("DOCKER_TLS_VERIFY", "1");
    for file in ["ca.pem", "cert.pem", "key.pem"] {
        fs::write(config.join(file), file).unwrap();
    }
    let build = builds.request(&before, &BuildQuota::default()).unwrap();
    until(|| build.result().is_some());
    build.result().unwrap().unwrap();
    std::env::set_var("DOCKER_DEFAULT_PLATFORM", "linux/amd64");
    write_proxy("implicit-two");
    let after = resolve();
    assert_eq!(after.key(), before.key());
    assert_eq!(builds.readiness(&after).unwrap(), BuildReadiness::Present);
    assert_eq!(
        wrq_runner::Builds::new(scratch.path(), "test", 512)
            .readiness(&after)
            .unwrap(),
        BuildReadiness::Present
    );
    assert!(builds
        .request(&after, &BuildQuota::default())
        .unwrap()
        .result()
        .unwrap()
        .is_ok());
    fs::remove_file(scratch.path().join("image")).unwrap();
    assert_eq!(builds.readiness(&after).unwrap(), BuildReadiness::Absent);
    let rebuilt = builds.request(&after, &BuildQuota::default()).unwrap();
    until(|| rebuilt.result().is_some());
    rebuilt.result().unwrap().unwrap();
    let with_empty = fs::read_to_string(&compose).unwrap();
    fs::write(
        &compose,
        with_empty.replace("        HTTPS_PROXY: ''\n", ""),
    )
    .unwrap();
    let omitted = resolve();
    assert_ne!(omitted.key(), before.key());
    assert!(!omitted.image_exists("test").unwrap());
}

#[test]
fn image_build_normal_failure_removes_intermediate_container() {
    let fake = MockEngine::install();
    let source = tempfile::tempdir().unwrap();
    let job = tree(source.path());
    fs::write(source.path().join("Dockerfile"), "FROM alpine\nRUN false\n").unwrap();
    let inputs = BuildInputs::resolve(source.path(), &job, "a", "wrq-test")
        .unwrap()
        .remove("job")
        .unwrap();
    let root = tempfile::tempdir().unwrap();
    let builds = wrq_runner::Builds::new(root.path(), "test", 512);
    let build = builds.request(&inputs, &BuildQuota::default()).unwrap();
    until(|| build.result().is_some());
    let failure = build.result().unwrap().unwrap_err();
    assert!(
        failure
            .tail
            .iter()
            .any(|line| line.contains("RUN false failed")),
        "{failure:?}"
    );
    assert_eq!(fake.docker(&["ps", "-a", "-q"]).text(), "");
    assert!(!inputs.image_exists("test").unwrap());
}

fn until(mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(3));
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
}

fn control_build(fake: MockEngineGuard, root: &Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;
    drop(fake);
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let executable = bin.join("docker");
    let state = root.display();
    fs::write(&executable, format!(r#"#!/bin/sh
if [ "$1 $2" = 'image inspect' ]; then
    [ -f '{state}/fault' ] && {{ echo 'daemon offline' >&2; exit 1; }}
    echo 'no such image' >&2; exit 1
fi
if [ "$1" != build ]; then exit 0; fi
printf '%s\n' "$*" >> '{state}/calls'
if [ -f '{state}/long' ]; then
    i=1; while [ "$i" -le 49 ]; do echo line-$i; i=$((i+1)); done
    printf '%063d🌱%0128d\n' 0 0; exit 1
fi
echo ready
while [ ! -f '{state}/release' ]; do sleep .01; done
[ ! -f '{state}/quiet-failure' ] || exit 1
while [ "$1" != --file ]; do shift; done
dockerfile=$2
while [ "$1" != -- ]; do shift; done
[ "$(cat "$dockerfile")" = 'FROM alpine' ] && [ -f "$2/compose.yml" ] || {{ echo 'build inputs lost'; exit 1; }}
i=1; while [ "$i" -le 80 ]; do echo line-$i >&2; i=$((i+1)); done
[ -f '{state}/pass' ] && exit 0
exit 1
"#)).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    std::env::set_var("WRQ_CONTAINER_SOCKET", "");
    let prior_path = std::env::var_os("PATH").unwrap_or_default();
    std::env::set_var(
        "PATH",
        std::env::join_paths(
            std::iter::once(bin.clone()).chain(std::env::split_paths(&prior_path)),
        )
        .unwrap(),
    );
    bin
}

#[test]
fn image_build_quiet_failure_ages_from_completion() {
    let fake = MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let inputs = BuildInputs::resolve(source.path(), &tree(source.path()), "job", "wrq-job")
        .unwrap()
        .remove("job")
        .unwrap();
    let _bin = control_build(fake, root.path());
    let runner = Runner::open(
        root.path().join("runner"),
        RunnerConfig {
            build_retention_age: Duration::from_secs(3600),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let builds = &runner.builds;
    let build = builds.request(&inputs, &BuildQuota::default()).unwrap();
    until(|| builds.log(&inputs).unwrap() == "ready\n");
    let log = root.path().join("runner/image-builds").join(inputs.key());
    fs::File::open(log)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    fs::write(root.path().join("quiet-failure"), "").unwrap();
    fs::write(root.path().join("release"), "").unwrap();
    until(|| build.result().is_some());
    runner.maintain().unwrap();
    let BuildReadiness::Failed(failure) = builds.readiness(&inputs).unwrap() else {
        panic!("maintenance evicted a newly failed image build");
    };
    assert_eq!(failure.tail, ["ready"]);
    assert_eq!(builds.log(&inputs).unwrap(), "ready\n");
}

#[test]
fn image_build_copy_does_not_block_other_keys() {
    use std::{
        os::unix::fs::PermissionsExt,
        sync::{mpsc, Arc},
    };
    let fake = MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let job = tree(source.path());
    let resolve = |id| {
        BuildInputs::resolve(source.path(), &job, id, "wrq-job")
            .unwrap()
            .remove("job")
            .unwrap()
    };
    let (a, b, blocked) = (resolve("a"), resolve("b"), resolve("blocked-log"));
    let a = Arc::new(a);
    let bin = control_build(fake, root.path());
    let runner =
        Arc::new(Runner::open(root.path().join("runner"), RunnerConfig::default()).unwrap());
    let running = runner.builds.request(&b, &BuildQuota::default()).unwrap();
    until(|| runner.builds.log(&b).unwrap() == "ready\n");
    let stale = root.path().join("runner/image-builds").join(a.key());
    fs::write(&stale, "previous build\n").unwrap();
    fs::create_dir(stale.with_file_name(blocked.key())).unwrap();
    let failed = runner
        .builds
        .request(&blocked, &BuildQuota::default())
        .unwrap();
    assert!(failed.result().unwrap().is_err());
    assert_eq!(runner.builds.log(&blocked).unwrap(), "");
    let cp = bin.join("cp");
    let path = root.path().display();
    fs::write(&cp, format!("#!/bin/sh\ntouch '{path}/copying'\nwhile [ ! -e '{path}/copy-release' ]; do sleep .01; done\necho 'copy failed' >&2\nexit 1\n")).unwrap();
    fs::set_permissions(cp, fs::Permissions::from_mode(0o755)).unwrap();
    let requester = Arc::clone(&runner);
    let input = Arc::clone(&a);
    let request = thread::spawn(move || {
        requester
            .builds
            .request(&input, &BuildQuota::default())
            .unwrap()
    });
    until(|| root.path().join("copying").exists());
    let checker = Arc::clone(&runner);
    let joining = Arc::clone(&a);
    let (tx, rx) = mpsc::channel();
    let check = thread::spawn(move || {
        let b = checker.builds.readiness(&b).unwrap();
        let a = checker.builds.readiness(&joining).unwrap();
        let log = checker.builds.log(&joining).unwrap();
        let joined = checker
            .builds
            .request(&joining, &BuildQuota::default())
            .unwrap();
        checker.maintain().unwrap();
        tx.send((a, b, log, joined)).ok();
    });
    let responsive = rx.recv_timeout(Duration::from_secs(2));
    fs::write(root.path().join("copy-release"), "").unwrap();
    fs::write(root.path().join("release"), "").unwrap();
    let copying = request.join().unwrap();
    check.join().unwrap();
    until(|| copying.result().is_some() && running.result().is_some());
    let (a_before, b_before, log, joined) =
        responsive.expect("copy blocked other keys or maintenance");
    assert!(matches!(a_before, BuildReadiness::Building(_)));
    assert!(matches!(b_before, BuildReadiness::Building(_)));
    assert!(log.is_empty(), "{log}");
    let failure = copying.result().unwrap().unwrap_err();
    assert!(copying.settlement_confirmed());
    assert!(
        failure.message.starts_with("image build failed:")
            && failure.message.contains("copy failed")
    );
    assert_eq!(joined.result(), Some(Err(failure.clone())));
    assert_eq!(
        runner.builds.readiness(&a).unwrap(),
        BuildReadiness::Failed(failure.clone())
    );
    let later = runner.builds.request(&a, &BuildQuota::default()).unwrap();
    assert_eq!(later.result(), Some(Err(failure)));
    assert_eq!(
        fs::read_to_string(root.path().join("calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

// r[verify jobs.image-build]
// r[verify jobs.image-log]
// r[verify jobs.image-failure]
// r[verify jobs.image-quota]
#[test]
fn image_build_outlives_waiters_streams_logs_and_shares_failure() {
    let fake = MockEngine::install();
    let root = tempfile::tempdir().unwrap();
    let source = tempfile::tempdir().unwrap();
    let job = tree(source.path());
    let resolve = |path| {
        BuildInputs::resolve(path, &job, "a", "wrq-actual")
            .unwrap()
            .remove("job")
            .unwrap()
    };
    let original_inputs = resolve(source.path());
    let _bin = control_build(fake, root.path());
    let runner = Runner::open(
        root.path().join("runner"),
        RunnerConfig {
            log_cap: 512,
            build_retention_age: Duration::ZERO,
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let builds = &runner.builds;
    assert_eq!(
        builds.readiness(&original_inputs).unwrap(),
        BuildReadiness::Absent
    );
    fs::write(root.path().join("fault"), "").unwrap();
    assert!(builds
        .readiness(&original_inputs)
        .unwrap_err()
        .to_string()
        .contains("daemon offline"));
    let quota = BuildQuota::default();
    let first = builds.request(&original_inputs, &quota).unwrap();
    until(|| builds.log(&original_inputs).unwrap().contains("ready"));
    wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
    let BuildReadiness::Building(progress) = builds.readiness(&original_inputs).unwrap() else {
        panic!("the shared build should still be running");
    };
    assert!(progress.elapsed >= progress.idle && progress.idle >= Duration::from_millis(40));
    assert!(first.progress().elapsed >= progress.elapsed);
    runner.maintain().unwrap();
    let replacement = tempfile::tempdir().unwrap();
    tree(replacement.path());
    let inputs = {
        let _m = MockEngine::install();
        resolve(replacement.path())
    };
    let another = builds.request(&inputs, &quota).unwrap();
    assert!(another.progress().elapsed >= progress.elapsed);
    drop(another);
    drop(first);
    source.close().unwrap();
    fs::write(root.path().join("release"), "").unwrap();
    let next = builds.request(&inputs, &quota).unwrap();
    until(|| next.result().is_some());
    let failure = next.result().unwrap().unwrap_err();
    assert_eq!(
        builds.readiness(&original_inputs).unwrap(),
        BuildReadiness::Failed(failure.clone())
    );
    assert_eq!(
        builds.readiness(&inputs).unwrap(),
        BuildReadiness::Failed(failure.clone())
    );
    assert_eq!(
        builds.log(&original_inputs).unwrap(),
        builds.log(&inputs).unwrap()
    );
    assert!(failure.message.starts_with("image build failed:"));
    assert_eq!(failure.tail.len(), 50, "{failure:?}");
    assert_eq!(failure.tail.first().unwrap(), "line-31");
    assert_eq!(failure.tail.last().unwrap(), "line-80");
    let log = builds.log(&inputs).unwrap();
    assert!(log.starts_with("ready\nline-1\n"));
    assert!(log.contains("output omitted"));
    assert!(log.ends_with("line-80\n"));
    assert!(log.len() <= 512);
    let directory = root.path().join("runner/image-builds");
    assert!(fs::read_dir(&directory).unwrap().all(|entry| !entry
        .unwrap()
        .file_type()
        .unwrap()
        .is_dir()));
    let orphan = directory.join(format!("{}.orphan", inputs.key()));
    fs::create_dir(&orphan).unwrap();
    runner.maintain().unwrap();
    assert!(!orphan.exists());
    fs::remove_file(root.path().join("fault")).unwrap();
    assert_eq!(builds.readiness(&inputs).unwrap(), BuildReadiness::Absent);
    assert_eq!(
        builds.log(&inputs).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    let calls = fs::read_to_string(root.path().join("calls")).unwrap();
    assert_eq!(calls.lines().count(), 1);
    assert!(calls.contains("--cpu-quota 400000"));
    assert!(calls.contains("--memory 8589934592"));
    assert!(!calls.contains("--cpuset"));
    for option in [
        "--build-arg=PROJECT=wrq-actual",
        "--target=test",
        "--network=none",
        "--isolation=default",
        "--pull",
        "--no-cache",
        "--add-host=local.test:127.0.0.1",
        "--label=image.test=checked",
    ] {
        assert!(calls.contains(option), "missing {option}: {calls}");
    }
    fs::write(root.path().join("pass"), "").unwrap();
    let next = builds.request(&inputs, &quota).unwrap();
    until(|| next.result().is_some());
    next.result().unwrap().unwrap();
    runner.maintain().unwrap();
    fs::write(root.path().join("long"), "").unwrap();
    let next = builds.request(&inputs, &quota).unwrap();
    until(|| next.result().is_some());
    let failure = next.result().unwrap().unwrap_err();
    assert_eq!(failure.tail.len(), 50);
    assert_eq!(failure.tail.first().unwrap(), "line-1");
    let (last, preceding) = failure.tail.split_last().unwrap();
    assert_eq!(preceding.last().unwrap(), "line-49");
    assert!(last.ends_with("[truncated]"));
    assert!(!last.contains('\u{fffd}'));
}
