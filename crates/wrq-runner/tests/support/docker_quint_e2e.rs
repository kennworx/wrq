//! The `e2e` set of the Quint checks: the holder model's own results need the real Quint and
//! Docker, so only `just e2e` runs them, against a local one.
#[path = "e2e_guard.rs"]
mod guard;
use super::scratch;
use std::fs;
use wrq_core::{Admission, JobFile, JobId, SizeSpec, TlaInput};
use wrq_runner::{expand_quint, Outcome, RunRequest, Runner, RunnerConfig, TlaFacts};

fn check(
    invariants: &[&str],
    must_fail: Option<&str>,
    expected: Outcome,
    engine: &str,
) -> TlaFacts {
    fs::create_dir_all("../../tmp").unwrap();
    let root = scratch::Scratch::new();
    let tree = root.path().join("tree");
    fs::create_dir_all(tree.join("model")).unwrap();
    fs::write(
        tree.join("model/holder.qnt"),
        include_bytes!("../fixtures/quint/holder.qnt"),
    )
    .unwrap();
    let expectation = must_fail.map_or_else(String::new, |name| format!("\nmust_fail='{name}'"));
    let invariants = invariants.join("','");
    let file = JobFile::parse(&format!("[jobs.check]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['{invariants}']\nconstraint='now <= 6'\nengine='{engine}'{expectation}")).unwrap();
    let job = file.quint("check").unwrap().unwrap();
    let tlx = include_str!("../../../../just/deps/tlx.rev").trim();
    let checker = if engine == "tlc" {
        format!("tlc 75266a897ba31ddd1a53a7213c2e62b518cb0f73bf609390e130282d48e9276a; tlx {tlx}")
    } else {
        format!("tlx {tlx}")
    };
    let input = TlaInput {
        configuration: "holder.qnt".into(),
        size: None,
        identity: format!(
            "{checker}; quint 8f5ca049111972f3cb64e7b4e5c18e71275b4dd3; apalache 0.62.4"
        ),
    };
    // The real Apalache JVM can exhaust the old 384 MiB fixture quota during compilation.
    let memory_mib = 1024;
    let mut expansion = expand_quint(
        "check",
        job,
        &input,
        &Admission {
            cpu_rounded_from: None,
            tmpfs_mib: 0,
            log_reserve_mib: 0,
            tools_max_bytes: wrq_core::tools_volume::DEFAULT_MAX_BYTES,
            id: JobId::new("quint"),
            cpus: vec![0],
            borrowed: vec![],
            memory_mib,
            tests_pool: None,
        },
        &SizeSpec {
            cpus: 1,
            memory_mib,
            // This cap only guards the verdict tests against a stuck attempt. It includes a
            // fresh Apalache JVM and compile on one CPU, which can take more than 10 s.
            time_cap_secs: 60,
            may_borrow: false,
            disk_cap_mib: None,
        },
    )
    .unwrap();
    expansion.compose.push_str("    network_mode: none\n");
    let runner = Runner::new(
        root.path().join("attempts"),
        RunnerConfig {
            host: format!(
                "quint-{}",
                root.path().file_name().unwrap().to_string_lossy()
            ),
            disk_floor: 0,
            supervisor: super::supervisor::binary(),
            ..RunnerConfig::default()
        },
    )
    .unwrap();
    runner
        .start_tla(
            RunRequest {
                id: "quint",
                tree: &tree,
                job: &expansion.job,
                cpu_ids: &[0],
                args: &[],
                project: "fixture",
                worktree: "/fixture",
                owner: None,
                tests_pool: None,
            },
            &expansion.compose,
            &expansion.exec,
            &job.checker_expectation(),
        )
        .unwrap();
    let waited = std::process::Command::new("timeout")
        .args(["300", "docker", "wait"])
        .args(runner.resources("quint").unwrap())
        .output()
        .unwrap();
    assert!(waited.status.success());
    let attempt = runner.poll("quint").unwrap();
    assert_eq!(
        attempt.outcome,
        Some(expected),
        "{:?}",
        runner.logs("quint").unwrap()
    );
    let facts = attempt.facts.unwrap().tla;
    assert!(facts.counts.unwrap().generated > 0);
    assert_eq!(runner.resources("quint").unwrap(), [] as [String; 0]);
    facts
}

#[test]
fn docker_quint_holder_passes_with_a_constraint() {
    if !guard::allowed() {
        return;
    }
    let counts = check(&["ReleasedNeverActs"], None, Outcome::Passed, "tlx")
        .counts
        .unwrap();
    assert_eq!(
        (counts.generated, counts.distinct, counts.depth),
        (1623, 335, 11)
    );
    check(&["ReleasedNeverActs"], None, Outcome::Passed, "tlc");
}

#[test]
fn docker_quint_holder_named_witness_settles_its_expectation() {
    if !guard::allowed() {
        return;
    }
    let both = ["NeverAtTheEnd", "ReleasedNeverActs"];
    let facts = check(&both, Some("NeverAtTheEnd"), Outcome::Passed, "tlx");
    assert!(
        facts
            .errors
            .iter()
            .any(|e| e == "Error: Invariant q_inv_NeverAtTheEnd is violated."),
        "{:?}",
        facts.errors
    );
    check(&both, Some("ReleasedNeverActs"), Outcome::Unexpected, "tlx");
    check(&both, None, Outcome::Unexpected, "tlx");
}
