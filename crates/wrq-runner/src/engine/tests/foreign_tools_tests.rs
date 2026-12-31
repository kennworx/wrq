use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crate::MockEngineGuard;
use wrq_core::JobFile;

use crate::{Attempt, RunRequest, Runner, RunnerConfig};

fn fixture() -> (MockEngineGuard, tempfile::TempDir, Runner, Attempt) {
    let fake = crate::MockEngine::install();
    let dir = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../tmp")).unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine\n    command: [sleep, '300']\n",
    )
    .unwrap();
    let runner = Runner::new(dir.path().join("state"), RunnerConfig::default()).unwrap();
    let job = JobFile::parse("[jobs.j]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='1g'\ntimeout='1m'\n").unwrap();
    let mut attempt = runner
        .start(RunRequest {
            id: "fixture",
            tree: &tree,
            job: job.job("j").unwrap(),
            cpu_ids: &[0],
            args: &[],
            project: "p",
            worktree: "/p",
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    runner.cancel("fixture").unwrap();
    attempt.id = "probe".into();
    (fake, dir, runner, attempt)
}

fn exact_image(fake: &crate::MockEngine, root: &Path) -> String {
    fake.image("minimal:latest", root);
    let result = fake.docker(&["image", "inspect", "--format", "{{.Id}}", "minimal:latest"]);
    assert_eq!(result.code, 0);
    result.text().trim().to_owned()
}

#[test]
fn foreign_tools_lost_reply_holds_reservation_when_the_daemon_launches_late() {
    let (fake, dir, runner, mut attempt) = fixture();
    attempt.boot_id = "stale-attempt-boot".into();
    let image = exact_image(&fake, dir.path());
    let hook_dir = dir.path().to_path_buf();
    fake.on_call(move |_engine, op| {
        if let Some(id) = op.strip_prefix("start --attach ") {
            let lent_file = hook_dir.join("state/lent-create-probe");
            if fs::metadata(&lent_file).map(|m| m.len()).unwrap_or(0) == 0 {
                return Some(Err(std::io::Error::other("missing lent-create-probe")));
            }
            let _ = fs::write(hook_dir.join("late-id"), id);
            return Some(Err(std::io::Error::other("start request timed out")));
        }
        if op.starts_with("remove_container ") {
            return Some(Err(std::io::Error::other("removal request timed out")));
        }
        if op.starts_with("list_containers") {
            return Some(Err(std::io::Error::other("hidden")));
        }
        None
    });
    let error = runner
        .check_tools_image(&attempt, &image, &[16, 17])
        .unwrap_err();
    let visible = runner.resources("probe").unwrap_or_default();
    let early_settlement = runner.settle_lent_create("probe", None).unwrap_or(false);
    fake.clear_hook();
    assert!(visible.is_empty());
    assert!(!early_settlement);
    assert!(error.to_string().contains("removal request timed out"));
    let id = fs::read_to_string(dir.path().join("late-id")).unwrap();
    let inspection = fake.docker(&["inspect", &id]);
    let inspection: serde_json::Value = serde_json::from_str(&inspection.text()).unwrap();
    assert_eq!(inspection[0]["Image"], image);
    assert_eq!(inspection[0]["HostConfig"]["CpusetCpus"], "16,17");
    assert_eq!(runner.resources("probe").unwrap(), [id.clone()]);
    assert_eq!(inspection[0]["State"]["Running"], false);
    assert!(runner.lent_create_pending("probe").unwrap());
    assert!(!runner.settle_lent_create("probe", None).unwrap());
    assert_eq!(fake.docker(&["start", &id]).code, 0);
    assert!(fake
        .docker(&["inspect", &id])
        .text()
        .contains("\"Running\":true"));
    // Recovery after a verified engine-host boot change finds the late container by ownership.
    fs::write(dir.path().join("state/lent-create-probe"), "previous-boot").unwrap();
    assert!(runner.settle_lent_create("probe", None).unwrap());
    assert!(runner.lent_create_cleaned("probe").unwrap());
    assert!(runner.resources("probe").unwrap().is_empty());
}

// r[verify jobs.image-tools]
// r[verify jobs.image-service]
#[test]
fn declared_foreign_tools_start_with_read_only_scripts_or_refuse_missing_tool() {
    let (fake, dir, runner, _) = fixture();
    let root = dir.path().join("image");
    let tree = dir.path().join("tree");
    fs::write(
        tree.join("compose.yml"),
        "services:\n  job:\n    image: alpine\n    entrypoint: [/opt/wrq/bin/wrq-tools-exec]\n    command: [sleep, '300']\n    environment: {WRQ_TOOLS_PROJECT: sample}\n    depends_on: [db]\n  db:\n    image: db:1\n    command: [sleep, '300']\n",
    )
    .unwrap();
    let sidecar_image = fake.image("db:1", &tree);
    let file = JobFile::parse("[jobs.j]\nkind='container'\ncompose='compose.yml'\nservice='job'\ncpus=1\nmemory='1g'\ntimeout='1m'\nimage='minimal'\ntools=true\n[images.minimal]\ndockerfile='Dockerfile'\n").unwrap();
    let job = file.job("j").unwrap();
    fs::create_dir_all(root.join("bin")).unwrap();
    std::os::unix::fs::symlink("/bin/sh", root.join("bin/sh")).unwrap();
    fs::create_dir_all(root.join("usr/bin")).unwrap();
    std::os::unix::fs::symlink("/usr/bin/env", root.join("usr/bin/env")).unwrap();
    install_tools(&root, "bash sh flock curl mise awk grep find cat chmod cp cut date dirname du head ln mkdir mktemp mv readlink realpath rm rmdir sha256sum sleep sort stat tail tee tr");
    for id in ["missing-jq", "compatible", "missing-entry", "bundled"] {
        if id == "compatible" {
            install_tools(&root, "jq");
        }
        if id == "bundled" {
            install_tools(&root, "wrq-tools-exec wrq-tools-install wrq-tools-env");
        }
        if matches!(id, "missing-entry" | "bundled") {
            fs::write(
                tree.join("compose.yml"),
                "services:\n  job:\n    image: alpine\n    command: [sleep, '300']\n",
            )
            .unwrap();
        }
        let image = exact_image(&fake, &root);
        let images = serde_json::from_value(serde_json::json!({
            "project": format!("p-{id}"),
            "keys": {"job": "a".repeat(64)},
            "base": {"service": "job", "image": "minimal:latest"}
        }))
        .unwrap();
        let attempt = runner
            .start_prepared(
                RunRequest {
                    id,
                    tree: &tree,
                    job,
                    cpu_ids: &[0],
                    args: &[],
                    project: "p",
                    worktree: "/p",
                    owner: None,
                    tests_pool: None,
                },
                &images,
            )
            .unwrap();
        assert!(!runner.lent_create_pending(id).unwrap());
        let refusal = match id {
            "missing-jq" => Some("missing jq"),
            "missing-entry" => Some("requires entrypoint: [/opt/wrq/bin/wrq-tools-exec]"),
            _ => None,
        };
        if let Some(reason) = refusal {
            assert!(
                matches!(&attempt.outcome, Some(crate::Outcome::Error(message)) if message.contains(reason)),
                "{:?}",
                attempt.outcome
            );
            assert!(runner.resources(id).unwrap().is_empty());
            assert_eq!(fake.docker(&["image", "rm", "minimal:latest"]).code, 0);
            continue;
        }
        assert_eq!(
            attempt.phase,
            crate::Phase::Running,
            "{:?}",
            attempt.outcome
        );
        let container = attempt.main_container_id.as_deref().unwrap();
        let inspect = fake.docker(&["inspect", container]);
        let inspect: serde_json::Value = serde_json::from_str(&inspect.text()).unwrap();
        assert_eq!(inspect[0]["Image"], image);
        let mounts = inspect[0]["Mounts"].as_array().unwrap();
        let scripts = mounts
            .iter()
            .find(|mount| mount["Destination"] == "/opt/wrq/bin");
        assert!(mounts
            .iter()
            .any(|mount| mount["Destination"] == "/opt/wrq/tools"));
        if id == "compatible" {
            let sidecar = runner
                .resources(id)
                .unwrap()
                .into_iter()
                .find(|other| other != container)
                .unwrap();
            let inspect = fake.docker(&["inspect", &sidecar]);
            let inspected: serde_json::Value = serde_json::from_str(&inspect.text()).unwrap();
            assert_eq!(inspected[0]["Image"], sidecar_image);
            let scripts = scripts.unwrap();
            assert_eq!(scripts["RW"], false);
            let source = Path::new(scripts["Source"].as_str().unwrap());
            for file in ["wrq-tools-exec", "wrq-tools-install", "wrq-tools-env"] {
                assert!(source.join(file).is_file());
            }
            assert_eq!(fake.docker(&["exec", container, "echo", "running"]).code, 0);
            assert_eq!(
                fake.docker(&["exec", container, "touch", "/opt/wrq/bin/replaced"])
                    .code,
                1
            );
        } else {
            assert!(scripts.is_none());
        }
        runner.cancel(id).unwrap();
        assert_eq!(fake.docker(&["image", "rm", "minimal:latest"]).code, 0);
    }
    assert_eq!(fake.docker(&["volume", "rm", "wrq-tools"]).code, 0);
}

fn install_tools(root: &Path, tools: &str) {
    let bin = root.join("usr/local/bin");
    fs::create_dir_all(&bin).unwrap();
    for tool in tools.split_whitespace() {
        let path = bin.join(tool);
        fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

// r[verify jobs.image-tools]
#[test]
fn foreign_tools_checks_exact_images_and_settles_answered_launches() {
    let (fake, dir, runner, attempt) = fixture();
    let root = dir.path().join("image");
    install_tools(&root, "bash");
    let image = exact_image(&fake, &root);
    assert!(runner
        .check_tools_image(&attempt, "minimal:latest", &[0])
        .unwrap_err()
        .to_string()
        .contains("exact image ID"));
    assert!(runner
        .check_tools_image(&attempt, &image, &[])
        .unwrap_err()
        .to_string()
        .contains("admitted CPU IDs"));
    let absent = format!("sha256:{}", "f".repeat(64));
    assert!(runner
        .check_tools_image(&attempt, &absent, &[0])
        .unwrap_err()
        .to_string()
        .contains("No such image"));
    assert!(!runner.lent_create_pending("probe").unwrap());
    assert!(runner
        .check_tools_image(&attempt, &image, &[0])
        .unwrap_err()
        .to_string()
        .contains("/bin/sh"));
    assert!(!runner.lent_create_pending("probe").unwrap());
    fs::create_dir(root.join("bin")).unwrap();
    std::os::unix::fs::symlink("/bin/sh", root.join("bin/sh")).unwrap();
    assert!(runner
        .check_tools_image(&attempt, &image, &[0])
        .unwrap_err()
        .to_string()
        .contains("missing jq"));
    assert!(!runner.lent_create_pending("probe").unwrap());
    install_tools(&root, "jq flock curl mise awk grep env chmod cp cut date dirname du head ln mkdir mktemp mv readlink realpath rm sha256sum sort stat tail tr");
    assert!(runner
        .check_tools_image(&attempt, &image, &[0])
        .unwrap_err()
        .to_string()
        .contains("missing find"));
    install_tools(&root, "find cat tee rmdir sleep");
    assert!(runner
        .check_tools_image(&attempt, &image, &[0])
        .unwrap_err()
        .to_string()
        .contains("missing /usr/bin/env"));
    fs::create_dir_all(root.join("usr/bin")).unwrap();
    fs::rename(root.join("usr/local/bin/env"), root.join("usr/bin/env")).unwrap();
    fs::write(
        root.join("usr/local/bin/du"),
        "#!/bin/sh\nfor arg do\n    case $arg in --exclude=*) exit 1 ;; esac\ndone\nexit 0\n",
    )
    .unwrap();
    assert!(runner
        .check_tools_image(&attempt, &image, &[0])
        .unwrap_err()
        .to_string()
        .contains("missing coreutils (du -sb --exclude)"));
    assert!(!runner.lent_create_pending("probe").unwrap());
    install_tools(&root, "du");
    assert!(!runner.check_tools_image(&attempt, &image, &[0]).unwrap());
    install_tools(&root, "wrq-tools-exec wrq-tools-install wrq-tools-env");
    assert!(runner.check_tools_image(&attempt, &image, &[0]).unwrap());
    assert!(!runner.lent_create_pending("probe").unwrap());
}
