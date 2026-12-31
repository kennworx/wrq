//! Quint models through the runner's container lifecycle, on the fake Docker's Quint image. The
//! holder model's own results need the real Quint and Docker: they are in [`e2e`].
#![expect(
    clippy::unwrap_used,
    reason = "fixture failures retain their call site"
)]
use std::{
    fs,
    time::{Duration, Instant},
};
use wrq_core::{Admission, JobFile, JobId, SizeSpec, TlaInput};
use wrq_runner::{expand_quint, Outcome, Phase, RunRequest, Runner, RunnerConfig, RunnerFact};

#[path = "support/docker_quint_e2e.rs"]
mod e2e;
#[path = "support/quint_window_e2e.rs"]
mod e2e_quint_window;
#[path = "support/scratch.rs"]
mod scratch;
#[path = "support/supervisor.rs"]
mod supervisor;

// r[verify jobs.resume-state]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "the test follows a checkpoint through resume"
)]
fn docker_quint_resume_reuses_emitted_files_from_its_checkpoint() {
    let fake = wrq_runner::MockEngine::install();
    fake.quint_image(None);
    fs::create_dir_all("../../tmp").unwrap();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let tree = root.path().join("tree");
    fs::create_dir_all(tree.join("model")).unwrap();
    fs::write(
        tree.join("model/holder.qnt"),
        include_bytes!("fixtures/quint/holder.qnt"),
    )
    .unwrap();
    let file = JobFile::parse("[jobs.check]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['ReleasedNeverActs']\nconstraint='now <= 1000000'").unwrap();
    let job = file.quint("check").unwrap().unwrap();
    let input = TlaInput {
        configuration: "holder.qnt".into(),
        size: None,
        identity: format!(
            "tlx {}; quint c61f2fe6b42eec930d917571e38c8efed1e55250; apalache 0.62.4",
            include_str!("../../../just/deps/tlx.rev").trim()
        ),
    };
    let mut expansion = expand_quint(
        "check",
        job,
        &input,
        &Admission {
            cpu_rounded_from: None,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
            id: JobId::new("pause"),
            cpus: vec![0],
            borrowed: vec![],
            memory_mib: 384,
            tests_pool: None,
        },
        &SizeSpec {
            cpus: 1,
            memory_mib: 384,
            // The fake's Quint emits at once: the first checkpoint after two seconds pauses it.
            time_cap_secs: 2,
            may_borrow: false,
            disk_cap_mib: None,
        },
    )
    .unwrap();
    expansion
        .compose
        .push_str("    network_mode: none\n    environment:\n      TLX_CHECKPOINT_SECS: '1'\n");
    let runner = Runner::new(
        root.path().join("attempts"),
        RunnerConfig {
            host: format!(
                "quint-pause-{}",
                root.path().file_name().unwrap().to_string_lossy()
            ),
            disk_floor: 0,
            supervisor: supervisor::binary(),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let request = |id| RunRequest {
        id,
        tree: &tree,
        job: &expansion.job,
        cpu_ids: &[0],
        args: &[],
        project: "fixture",
        worktree: "/fixture",
        owner: None,
        tests_pool: None,
    };
    runner
        .start_tla(
            request("pause"),
            &expansion.compose,
            &expansion.exec,
            &job.checker_expectation(),
        )
        .unwrap();
    let wait = |id: &str| {
        let resources = runner.resources(id).unwrap();
        let mut args: Vec<&str> = vec!["wait"];
        args.extend(resources.iter().map(String::as_str));
        let reply = fake.docker(&args);
        assert_eq!(reply.code, 0, "{id}: {}", reply.text());
        runner.poll(id).unwrap()
    };
    let first = wait("pause");
    if cfg!(target_os = "linux") {
        assert!(first.facts.as_ref().unwrap().cap_reason.is_some());
    }
    assert!(
        matches!(first.outcome, Some(Outcome::Paused(_))),
        "{first:?}"
    );
    let checkpoint = first.checkpoint.unwrap();
    let emitted = runner
        .checkpoint_directory(&checkpoint)
        .unwrap()
        .join(".wrq-emit/holder_Quint.cfg");
    let original = fs::read(&emitted).unwrap();
    let mut resumed = expansion.exec.clone();
    resumed.cap_secs = 0;
    runner
        .start_tla_from(
            request("pause-1"),
            &expansion.compose,
            &resumed,
            &job.checker_expectation(),
            Some(&checkpoint),
        )
        .unwrap();
    let second = wait("pause-1");
    assert!(
        matches!(second.outcome, Some(Outcome::Paused(_))),
        "{second:?}"
    );
    assert_eq!(fs::read(emitted).unwrap(), original);
    assert_eq!(runner.resources("pause-1").unwrap(), [] as [String; 0]);
}

/// The records an attempt has so far, in the order the runner replays them.
fn records(attempt: &wrq_runner::Attempt) -> Vec<wrq_runner::LevelRecord> {
    attempt
        .level_facts
        .iter()
        .map(|RunnerFact::Level { record, .. }| record.clone())
        .collect()
}

/// The `slow`-style fixture as a Quint model: a Quint job records what a TLA job records. Rows
/// with states appear while it runs, the pause carries the probe, and a resume continues the
/// series. The job runs the supervisor the runner installs, as on a host, on the fake
/// Docker's Quint image, whose engine runs on and checkpoints with `TLX_CHECKPOINT_SECS` set.
// r[verify jobs.model-progress]
// r[verify jobs.model-time-cap]
#[test]
fn docker_quint_slow_model_records_rows_pauses_with_a_probe_and_resumes_its_series() {
    quint_rows_pause_and_resume(false);
}

#[expect(
    clippy::too_many_lines,
    reason = "one Quint fixture follows rows, pause, probe and resume"
)]
fn quint_rows_pause_and_resume(long_window: bool) {
    if !long_window {
        std::env::set_var("WRQ_HEARTBEAT_INTERVAL_MS", "200");
    }
    let fake = wrq_runner::MockEngine::install();
    fake.quint_image(None);
    fs::create_dir_all("../../tmp").unwrap();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let tree = root.path().join("tree");
    fs::create_dir_all(tree.join("model")).unwrap();
    fs::write(
        tree.join("model/slow.qnt"),
        include_bytes!("fixtures/quint/slow.qnt"),
    )
    .unwrap();
    let file = JobFile::parse("[jobs.slow]\nkind='quint'\nmodel='slow.qnt'\nmodule='slow'\ninit='init'\nstep='step'\ninvariants=['NonNegative']").unwrap();
    let job = file.quint("slow").unwrap().unwrap();
    let input = TlaInput {
        configuration: "slow.qnt".into(),
        size: None,
        identity: format!(
            "tlx {}; quint c61f2fe6b42eec930d917571e38c8efed1e55250; apalache 0.62.4",
            include_str!("../../../just/deps/tlx.rev").trim()
        ),
    };
    let mut expansion = expand_quint(
        "slow",
        job,
        &input,
        &Admission {
            cpu_rounded_from: None,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
            id: JobId::new("slow"),
            cpus: vec![0],
            borrowed: vec![],
            memory_mib: 384,
            tests_pool: None,
        },
        &SizeSpec {
            cpus: 1,
            memory_mib: 384,
            // The e2e case reaches the ten-second heartbeat; the gate requests pause on a row.
            time_cap_secs: if long_window { 12 } else { 8 },
            may_borrow: false,
            disk_cap_mib: None,
        },
    )
    .unwrap();
    expansion
        .compose
        .push_str("    network_mode: none\n    environment:\n      TLX_CHECKPOINT_SECS: '1'\n");
    let runner = Runner::new(
        root.path().join("attempts"),
        RunnerConfig {
            host: format!(
                "quint-slow-{}",
                root.path().file_name().unwrap().to_string_lossy()
            ),
            disk_floor: 0,
            supervisor: supervisor::binary(),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    let request = |id| RunRequest {
        id,
        tree: &tree,
        job: &expansion.job,
        cpu_ids: &[0],
        args: &[],
        project: "fixture",
        worktree: "/fixture",
        owner: None,
        tests_pool: None,
    };
    let expectation = job.checker_expectation();
    runner
        .start_tla(
            request("slow"),
            &expansion.compose,
            &expansion.exec,
            &expectation,
        )
        .unwrap();
    // Rows with states appear while the job runs, before its pause. The fake emits a level each
    // second once Quint has emitted the model.
    let deadline = Instant::now() + Duration::from_secs(55);
    let live = loop {
        let attempt = runner.poll("slow").unwrap();
        if records(&attempt).iter().any(|record| record.counts_known) {
            break attempt;
        }
        assert!(
            attempt.phase != Phase::Ended && Instant::now() < deadline,
            "no row with states while it ran: {attempt:?}"
        );
        wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
    };
    assert_eq!(live.outcome, None, "{live:?}");
    if !long_window {
        runner.request_pause("slow").unwrap();
    }
    let wait = |id: &str| {
        let resources = runner.resources(id).unwrap();
        let mut args: Vec<&str> = vec!["wait"];
        args.extend(resources.iter().map(String::as_str));
        let reply = fake.docker(&args);
        assert_eq!(reply.code, 0, "{id}: {}", reply.text());
        runner.poll(id).unwrap()
    };
    let first = wait("slow");
    assert!(
        matches!(first.outcome, Some(Outcome::Paused(_))),
        "{first:?}"
    );
    let facts = first.facts.as_ref().unwrap();
    if long_window {
        assert!(facts.elapsed_ms >= 10_000, "{facts:?}");
    }
    assert!(
        facts.tla.probe.is_some(),
        "the pause line carries the probe: {facts:?}"
    );
    let earlier = records(&first);
    assert!(earlier.len() >= records(&live).len());
    assert!(
        earlier.iter().any(|record| record.counts_known),
        "{earlier:?}"
    );
    let checkpoint = first.checkpoint.clone().unwrap();
    let mut resumed = expansion.exec.clone();
    // The cap counts prior attempts too. The long-window case leaves 15 s for a heartbeat after
    // recovery; the gate case requests a pause as soon as a resumed row appears.
    resumed.cap_secs = facts.elapsed_ms.div_ceil(1000) + 15;
    resumed.prior_levels.clone_from(&earlier);
    resumed.prior_running_ms = facts.elapsed_ms;
    resumed.recovery = Some(checkpoint.recovery.clone());
    runner
        .start_tla_from(
            request("slow-1"),
            &expansion.compose,
            &resumed,
            &expectation,
            Some(&checkpoint),
        )
        .unwrap();
    if !long_window {
        let deadline = Instant::now() + Duration::from_secs(55);
        loop {
            let attempt = runner.poll("slow-1").unwrap();
            if records(&attempt).len() > 1 {
                break;
            }
            assert!(
                attempt.phase != Phase::Ended && Instant::now() < deadline,
                "no resumed row: {attempt:?}"
            );
            wrq_runner::clock::sleep_blocking(Duration::from_millis(50));
        }
        runner.request_pause("slow-1").unwrap();
    }
    let second = wait("slow-1");
    assert!(
        matches!(second.outcome, Some(Outcome::Paused(_))),
        "{second:?}"
    );
    let later = records(&second);
    assert_eq!(later[0].kind, "resume", "{later:?}");
    assert_eq!(
        later[0].counts.depth,
        earlier
            .iter()
            .rfind(|r| r.counts_known)
            .unwrap()
            .counts
            .depth,
        "the series continues where the first attempt left it"
    );
    assert!(later[0].running_ms >= facts.elapsed_ms, "{later:?}");
    assert!(later.len() > 1, "the resumed attempt records its own rows");
    assert_eq!(runner.resources("slow-1").unwrap(), [] as [String; 0]);
}
