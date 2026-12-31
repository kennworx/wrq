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
    let pins = std::process::Command::new("bash")
        .arg("../../just/scripts/engine-identity.sh")
        .output()
        .unwrap();
    assert!(
        pins.status.success(),
        "{}",
        String::from_utf8_lossy(&pins.stderr)
    );
    let host = wrq_core::HostConfig::parse(&format!(
        "[cpus]\ntla=[0]\ngeneral=[]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[tla]\n{}",
        String::from_utf8(pins.stdout).unwrap()
    ))
    .unwrap();
    let input = TlaInput {
        configuration: "holder.qnt".into(),
        size: None,
        identity: host.tla.quint_identity(job.engine).unwrap(),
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
    let started = runner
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
    assert!(
        started.outcome.is_none(),
        "Quint start: {:?}",
        started.outcome
    );
    let waited = std::process::Command::new("timeout")
        .args(["300", "docker", "wait"])
        .args(runner.resources("quint").unwrap())
        .output()
        .unwrap();
    assert!(waited.status.success(), "docker wait: {waited:?}");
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
    // Checking the history keeps tlx from projecting away the four witness variables.
    // The full model has 335 distinct states through tick 6, or 453 without the constraint.
    let invariants = ["ReleasedNeverActs", "WitnessHistoryConsistent"];
    let counts = check(&invariants, None, Outcome::Passed, "tlx")
        .counts
        .unwrap();
    assert_eq!(
        (counts.generated, counts.distinct, counts.depth),
        (1724, 335, 11)
    );
    let tlc = check(&invariants, None, Outcome::Passed, "tlc");
    assert_eq!(tlc.counts.unwrap().distinct, counts.distinct);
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
