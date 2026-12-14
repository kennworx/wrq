use crate::{fixtures, service, Coordinator, Request, Response, SqliteStore, Store};
use std::{
    fs,
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::Path,
    thread,
    time::{Duration, Instant},
};
use wrq_runner::MockEngine;

pub(crate) fn ask<S: Store>(
    coordinator: &mut Coordinator<S>,
    request: &Request,
) -> thread::JoinHandle<Response> {
    let (client, server) = UnixStream::pair().unwrap();
    client
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let reader = thread::spawn(move || serde_json::from_reader(client).unwrap());
    service::respond_parsed(
        coordinator,
        &|_, _| unreachable!(),
        server,
        request,
        &|_| {},
    );
    reader
}

fn reply(reader: thread::JoinHandle<Response>) -> Response {
    reader.join().unwrap()
}

#[test]
fn base_image_prune_selection_pages_fit_the_remote_fence_transport() {
    use crate::{
        base_prune::{select_page, SELECT},
        runner_transport::{Remote, RunnerClient, RunnerReply, RunnerRequest},
    };
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("docker");
    let old_path = std::env::var_os("PATH");
    let mut paths = vec![dir.path().to_path_buf()];
    if let Some(ref old) = old_path {
        paths.extend(std::env::split_paths(old));
    }
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    let remote = Remote {
        context: "test".into(),
        container: "runner".into(),
    };
    let inventory: Vec<_> = (0..1000)
        .map(|n| format!("localhost/checker:{n:064x}"))
        .collect();
    assert!(serde_json::to_vec(&inventory).unwrap().len() > usize::from(u16::MAX));
    for offset in [0_usize, 4, 996] {
        let cursor = offset.checked_sub(1).map(|i| &inventory[i]);
        let response = RunnerReply {
            version: wrq_core::PROTOCOL_VERSION,
            image_ids: select_page(inventory.clone(), cursor),
            ..RunnerReply::default()
        };
        let payload = serde_json::to_string(&response).unwrap();
        fs::write(&path, format!("#!/bin/sh\nprintf '%s\\n' '{payload}'\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        let request = RunnerRequest {
            image_ids: cursor.into_iter().cloned().collect(),
            ..RunnerRequest::new(SELECT, "prune")
        };
        let reply = remote.call(&request).unwrap();
        assert_eq!(reply.image_ids, inventory[offset..offset + 4]);
    }
    if let Some(old) = old_path {
        std::env::set_var("PATH", old);
    }
}

#[test]
fn base_image_prune_keeps_newest_alias_used_other_components_and_live_pins() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    fs::write(root.join("Dockerfile"), "FROM alpine:3.20\n").unwrap();
    let tags: Vec<_> = (0..8)
        .map(|i| format!("localhost/checker:{i:064x}"))
        .collect();
    let docker = |args: &[&str]| assert_eq!(fake.docker(args).code, 0, "{args:?}");
    for (i, tag) in tags.iter().enumerate() {
        let component = if i == 7 { "job" } else { "job-base-image" };
        docker(&[
            "build",
            "--tag",
            tag,
            "--label",
            "wrq.managed=true",
            "--label",
            &format!("wrq.component={component}"),
            "--label",
            &format!("wrq.pin={i:064x}"),
            "--label",
            &format!("wrq.created={i}"),
            "--",
            root.to_str().unwrap(),
        ]);
    }
    docker(&["tag", &tags[0], "localhost/checker:current"]);
    docker(&["create", "--name", "using-old", &tags[1], "true"]);
    let mut coordinator = fixtures::basic(root).unwrap();
    let mut apply = Request::new("images-base-prune");
    apply.id = Some("prune".into());
    let mut submission = fixtures::container_submission("direct-pin").unwrap();
    let compose = format!("services: {{job: {{image: '{}'}}}}", tags[2]);
    submission.archive = crate::archive_tests::archive_files(&[("compose.yml", &compose)]);
    coordinator.submit(&submission, 1000).unwrap();
    coordinator.cancel("job-1", 1001).unwrap();
    let plan = Request::new("images-base-plan");
    let skipped = reply(ask(&mut coordinator, &plan)).image_plan.unwrap();
    assert!(skipped
        .text
        .contains("cannot establish all image references of live job direct-pin"));
    docker(&["image", "inspect", &tags[2]]);
    coordinator.cancel("direct-pin", 1002).unwrap();
    let other = tempfile::tempdir_in("../../tmp").unwrap();
    let mut second = fixtures::basic(other.path()).unwrap();
    let before = fake.calls();
    let refusal = reply(ask(&mut coordinator, &apply));
    assert!(refusal
        .error
        .is_some_and(|error| error.contains("fence directory unavailable")));
    assert_eq!(fake.calls(), before);
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", root);
    second.submit(&submission, 1003).unwrap();
    let refusal = reply(ask(&mut coordinator, &apply));
    assert!(refusal
        .error
        .is_some_and(|error| error.contains("unknown image references")));
    let preview = reply(ask(&mut coordinator, &Request::new("images-base-plan")))
        .image_plan
        .unwrap();
    assert_eq!(preview.would_remove, 2);
    docker(&["image", "inspect", &tags[2]]);
    assert_eq!(preview.keep, 5);
    for (i, tag) in tags.iter().enumerate() {
        assert_eq!(
            preview.text.contains(&format!("would remove {tag}")),
            matches!(i, 2 | 3)
        );
        docker(&["image", "inspect", tag]);
    }
    second.cancel("job-1", 1004).unwrap();
    second.cancel("direct-pin", 1005).unwrap();
    crate::image_fence::intake(&second, false).unwrap();
    let result = reply(ask(&mut coordinator, &apply));
    let report = result
        .image_plan
        .unwrap_or_else(|| panic!("{:?}", result.error));
    for tag in &tags[2..4] {
        assert!(report.text.contains(&format!("removed {tag}")));
        assert_ne!(fake.docker(&["image", "inspect", tag]).code, 0);
    }
    let empty = reply(ask(&mut coordinator, &apply)).image_plan.unwrap();
    assert_eq!(empty.text, "no base image removal candidates\n");
    docker(&["image", "rm", "localhost/checker:current"]);
    docker(&["rm", "using-old"]);
    for (i, tag) in tags.iter().enumerate() {
        if !matches!(i, 2 | 3) {
            docker(&["image", "rm", tag]);
        }
    }
}

#[test]
fn intake_clearance_refuses_active_build_work_and_keeps_the_record() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path();
    let mut coordinator = fixtures::basic(root).unwrap();
    coordinator.cancel("job-1", 1001).unwrap();
    coordinator.local_host = Some("local".into());
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", root);
    let (path, active) = crate::image_fence::local_build_work().unwrap().unwrap();
    let id = path.file_name().unwrap().to_str().unwrap();
    let mut apply = Request::new("images-base-prune");
    apply.id = Some("prune".into());
    assert!(reply(ask(&mut coordinator, &apply))
        .error
        .unwrap()
        .contains(id));
    let mut clear = Request::new("images-base-clear-intake");
    clear.id = Some(id.into());
    clear.host = Some("local".into());
    assert!(reply(ask(&mut coordinator, &clear))
        .error
        .unwrap()
        .contains("in flight"));
    drop(active);
    let tag = "localhost/tool:v1";
    fake.image_with_labels(
        tag,
        root,
        [
            ("wrq.managed", "true"),
            ("wrq.component", "job-base-image"),
            ("wrq.pin", "v1"),
            ("wrq.created", "1"),
        ]
        .map(|(k, v)| (k.into(), v.into()))
        .into(),
    );
    let compose = running_service(&fake, root, "foreign", &format!("image: {tag}"));
    assert!(reply(ask(&mut coordinator, &clear))
        .error
        .unwrap()
        .contains("foreign"));
    compose("down");
    assert!(reply(ask(&mut coordinator, &clear)).image_plan.is_some());
    assert!(root.join(id).exists());
    assert!(reply(ask(&mut coordinator, &clear))
        .error
        .unwrap()
        .contains("already"));
    assert!(reply(ask(&mut coordinator, &apply)).error.is_none());
}

pub(crate) fn running_service<'a>(
    fake: &'a MockEngine,
    root: &Path,
    project: &'a str,
    declaration: &str,
) -> impl Fn(&str) + 'a {
    let file = root.join("clearance-compose.yml");
    fs::write(
        &file,
        format!("services:\n  job:\n    {declaration}\n    command: ['sh', '-c', 'sleep 300']\n"),
    )
    .unwrap();
    let compose = move |action: &str| {
        let mut args = vec![
            "compose",
            "--project-name",
            project,
            "--file",
            file.to_str().unwrap(),
            action,
        ];
        if matches!(action, "create" | "start") {
            args.push("job");
        }
        let reply = fake.docker(&args);
        assert_eq!(reply.code, 0, "compose {action}");
    };
    compose("create");
    compose("start");
    compose
}

// Needs just over 5 s to cross the previous clearance RPC deadline.
#[test]
fn intake_clearance_remote_waits_for_slow_inspection_and_reports_lost_reply() {
    use crate::runner_transport::{Remote, RunnerClient, RunnerReply, RunnerRequest};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("docker");
    let old_path = std::env::var_os("PATH");
    let mut paths = vec![dir.path().to_path_buf()];
    if let Some(ref old) = old_path {
        paths.extend(std::env::split_paths(old));
    }
    std::env::set_var("PATH", std::env::join_paths(paths).unwrap());
    let remote = Remote {
        context: "test".into(),
        container: "runner".into(),
    };
    let request = RunnerRequest::new("runner-images-base-clear-intake", "pool-token");
    let reply = RunnerReply {
        version: wrq_core::PROTOCOL_VERSION,
        ..Default::default()
    };
    let install = |body: &str| {
        fs::write(&path, format!("#!/bin/sh\nset -e\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    };
    install(&format!(
        "sleep 5.15\nprintf '%s\\n' '{}'",
        serde_json::to_string(&reply).unwrap()
    ));
    remote.call(&request).unwrap();
    install("exit 1");
    assert!(format!("{:#}", remote.call(&request).unwrap_err()).contains("outcome unknown"));
    if let Some(old) = old_path {
        std::env::set_var("PATH", old);
    }
}

pub(crate) fn delay_call(fake: &MockEngine, root: &Path, command: &str) {
    let root = root.to_path_buf();
    let expected = command.to_owned();
    let delayed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    fake.on_call(move |_, op| {
        let matched = (expected == "image ls" && op == "list_images")
            || (expected == "image inspect" && op.starts_with("inspect_image "))
            || (expected == "image rm" && op.starts_with("delete_image "))
            || (expected == "container ls" && op.starts_with("list_containers"))
            || (expected.starts_with("build") && op.starts_with("build "));
        if matched && !delayed.swap(true, std::sync::atomic::Ordering::SeqCst) {
            let _ = fs::write(root.join("inventory"), "");
            for _ in 0..200 {
                if root.join("release").exists() {
                    break;
                }
                wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
            }
            let _ = fs::write(root.join("call-finished"), "");
            if expected == "image inspect" {
                return Some(Err(std::io::Error::other("simulated inspect failure")));
            }
        }
        None
    });
}

#[test]
fn base_image_prune_delayed_inventory_leaves_status_and_lease_responsive() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    delay_call(&fake, &root, "image ls");
    let config = wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3,4,5,6,7]\ngeneral=[8]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'\nrefuse_run=false").unwrap();
    let mut coordinator = Coordinator::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.clone(),
        config,
        120_000,
    )
    .unwrap();
    let mut submission = fixtures::tla_submission().unwrap();
    submission.lease = Some("secret".into());
    let job = coordinator.submit(&submission, 1).unwrap();
    let preview = ask(&mut coordinator, &Request::new("images-base-plan"));
    let deadline = Instant::now() + Duration::from_secs(2);
    while !root.join("inventory").exists() {
        assert!(Instant::now() < deadline);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    coordinator.local_host = Some("local".into());
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", &root);
    fs::write(root.join("batch-prune"), r#"{"state":"ambiguous","versions":["localhost/tool:old"],"epoch":1,"owner":"test","at_ms":0}"#).unwrap();
    let mut clear = Request::new("images-base-clear");
    clear.host = Some("local".into());
    clear.id = Some("prune".into());
    assert!(reply(ask(&mut coordinator, &clear)).image_plan.is_some());
    assert!(coordinator.base_preview.strong_count() > 0);
    std::env::remove_var("WRQ_IMAGE_FENCE_DIR");
    let mut status = Request::new("status");
    status.id = Some(job.id.clone());
    assert_eq!(reply(ask(&mut coordinator, &status)).jobs[0].id, job.id);
    let mut wait = status;
    wait.verb = "wait".into();
    wait.lease = submission.lease;
    assert!(reply(ask(&mut coordinator, &wait)).error.is_none());
    assert!(coordinator.public_lease_deadline(&job) > job.lease_until);
    let mut submit = Request::new("submit");
    submit.submission = Some(fixtures::container_submission("new-pin").unwrap());
    assert!(reply(ask(&mut coordinator, &submit)).error.is_none());
    let refusal = reply(ask(&mut coordinator, &Request::new("images-base-prune")));
    assert!(refusal.error.unwrap().contains("in progress"));
    fs::write(root.join("release"), "").unwrap();
    assert!(reply(preview).image_plan.is_some());
}

#[test]
fn base_image_prune_active_removal_outlives_client_and_blocks_intake_after_restart() {
    let fake = MockEngine::install();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut coordinator = fixtures::basic(&root).unwrap();
    coordinator.cancel("job-1", 1001).unwrap();
    coordinator.save_when_due(true, 1002).unwrap();
    let config = coordinator.state.ledger.config().clone();
    let mut tags = Vec::new();
    fs::write(root.join("Dockerfile"), "FROM alpine:3.20\n").unwrap();
    for i in 0..4 {
        let tag = format!("localhost/checker:v{i}");
        assert_eq!(
            fake.docker(&[
                "build",
                "--tag",
                &tag,
                "--label",
                "wrq.managed=true",
                "--label",
                "wrq.component=job-base-image",
                "--label",
                &format!("wrq.pin=v{i}"),
                "--label",
                &format!("wrq.created={i}"),
                "--",
                root.to_str().unwrap()
            ])
            .code,
            0
        );
        tags.push(tag);
    }
    delay_call(&fake, &root, "image rm");
    std::env::set_var("WRQ_IMAGE_FENCE_DIR", &root);
    let (client, server) = UnixStream::pair().unwrap();
    let mut apply = Request::new("images-base-prune");
    apply.id = Some("prune".into());
    service::respond_parsed(
        &mut coordinator,
        &|_, _| unreachable!(),
        server,
        &apply,
        &|_| {},
    );
    let active = coordinator.base_preview.clone();
    let deadline = Instant::now() + Duration::from_secs(3);
    while !root.join("inventory").exists() {
        assert!(Instant::now() < deadline, "removal did not start");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    drop(client);
    drop(coordinator);
    let mut restarted = Coordinator::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.clone(),
        config,
        120_000,
    )
    .unwrap();
    let mut pin = fixtures::container_submission("late-pin").unwrap();
    pin.archive = crate::archive_tests::archive_files(&[(
        "compose.yml",
        "services: {job: {image: 'localhost/checker:v0'}}",
    )]);
    assert!(restarted
        .submit(&pin, 1003)
        .unwrap_err()
        .to_string()
        .contains("fence"));
    fs::write(root.join("release"), "").unwrap();
    while active.strong_count() != 0 {
        assert!(Instant::now() < deadline);
        wrq_runner::clock::sleep_blocking(Duration::from_millis(10));
    }
    assert_ne!(fake.docker(&["image", "inspect", &tags[0]]).code, 0);
    for tag in &tags[1..] {
        assert_eq!(fake.docker(&["image", "rm", tag]).code, 0);
    }
}
