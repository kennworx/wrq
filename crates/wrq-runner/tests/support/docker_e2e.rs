//! The `e2e` set of the runner's acceptance checks: they need a real Docker, so only `just e2e`
//! runs them, against a local one. A memory kill by the kernel, and wrq's own gate as a job.
use super::{assert_clean, cancel_patiently, poll_patiently, scratch};
#[cfg(target_os = "linux")]
use super::{docker, finish, fixture, kernel_oom_source, start};
#[path = "e2e_guard.rs"]
mod guard;
use std::{fs, time::Duration};
use wrq_core::JobFile;
use wrq_runner::{Outcome, Phase, RunRequest, Runner, RunnerConfig};

/// Run separately with `WRQ_BIND_GATE_TREE` naming a shipped copy of this checkout.
/// The regular gate skips this proof because it starts another complete repository gate.
#[test]
#[ignore = "starts a complete repository gate; run separately to avoid recursion"]
fn docker_wrq_gate_runs_unmodified_compose_as_a_job() {
    if !guard::allowed() {
        return;
    }
    let tree = fs::canonicalize(std::env::var_os("WRQ_BIND_GATE_TREE").unwrap()).unwrap();
    assert_eq!(
        fs::read_to_string(tree.join("docker.compose/clippy.yml")).unwrap(),
        include_str!("../../../../docker.compose/clippy.yml")
    );
    let dir = scratch::Scratch::under(tree.parent().unwrap());
    let config = RunnerConfig {
        host: format!(
            "bind-proof-{}",
            dir.path().file_name().unwrap().to_string_lossy()
        ),
        ..RunnerConfig::default()
    };
    let runner = Runner::new(dir.path().join("attempts"), config).unwrap();
    let file = JobFile::parse(&fs::read_to_string(tree.join(".wrq.toml")).unwrap()).unwrap();
    let job = file.job("gate").unwrap();
    let cpu_ids: Vec<_> = (0..job.resources.cpus).collect();
    let mut attempt = runner
        .start(RunRequest {
            id: "acceptance",
            tree: &tree,
            job,
            cpu_ids: &cpu_ids,
            args: &[],
            project: "wrq",
            worktree: tree.to_str().unwrap(),
            owner: None,
            tests_pool: None,
        })
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(3600);
    while attempt.phase != Phase::Ended {
        if std::time::Instant::now() >= deadline {
            cancel_patiently(&runner, "acceptance");
            panic!("repository gate proof timed out");
        }
        attempt = poll_patiently(&runner, "acceptance");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(100));
    }
    for line in runner.logs("acceptance").unwrap() {
        eprintln!("{}", line.text);
    }
    assert_eq!(attempt.outcome, Some(Outcome::Passed));
    assert_clean(&runner);
}

#[test]
#[cfg(target_os = "linux")]
fn docker_kernel_oom_evidence_under_concurrent_load() {
    assert!(
        guard::allowed(),
        "run through just e2e on a disposable Docker host"
    );
    kernel_oom_source().expect("kernel OOM proof requires readable container memory.events");
    let results = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8).map(|_| scope.spawn(|| {
            let (mut missed, mut retained) = (0, 0);
            for _ in 0..8 {
                let (dir, runner, job) = fixture("cat /dev/zero > /work/full");
                fs::write(dir.path().join("tree/compose.yml"), "services:\n  job:\n    image: alpine:3.20\n    tmpfs: ['/work:size=256m']\n    working_dir: /work\n").unwrap();
                start(&dir, &runner, &job);
                let id = runner.resources("acceptance").unwrap().remove(0);
                docker(&["wait", &id]);
                let value: serde_json::Value = serde_json::from_str(&docker(&["inspect", &id])).unwrap();
                if value[0]["State"]["OOMKilled"] == false { missed += 1; }
                let ended = finish(&runner);
                let full_id = value[0]["Id"].as_str().unwrap();
                if runner.directory("acceptance").join("oom").join(full_id).is_file() { retained += 1; }
                assert_clean(&runner);
                assert_eq!(ended.outcome, Some(Outcome::Oom), "{full_id}: {value}");
            }
            (missed, retained)
        })).collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>()
    });
    let missed: usize = results.iter().map(|(missed, _)| missed).sum();
    let retained: usize = results.iter().map(|(_, retained)| retained).sum();
    assert!(
        retained > 0,
        "no kernel evidence captured despite readable container cgroups"
    );
    eprintln!("64 memory kills: {missed} Docker flags absent; {retained} kernel evidence records; all oom");
}
