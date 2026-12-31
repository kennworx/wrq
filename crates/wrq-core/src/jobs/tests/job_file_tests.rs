use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::job_file::{
    find_job_file, ContainerJob, JobFile, JobFileError, Kind, MemoryCap, JOB_FILE_NAME,
};
use crate::job_file_units::Memory;

const GATE: &str = r#"
[jobs.gate]
kind = "container"
cpus = 8
memory = "16g"
timeout = "45m"
priority = 50
compose = "docker.compose/ci.yml"
service = "job"
command = ["gate"]
volumes = ["cargo-registry", "sccache"]
outputs = ["tmp/report.xml", "tmp/gate.log"]

[jobs.test]
kind = "container"
cpus = 4
memory = "8g"
timeout = "20m"
compose = "docker.compose/ci.yml"
service = "job-pg"

[jobs.test.sidecars.db]
cpus = 2
memory = "4g"

[jobs.model]
kind = "tla"
size = "small"
spec = "Spec"
cfgs = ["Spec.cfg"]
"#;

fn gate_file() -> JobFile {
    JobFile::parse(GATE).unwrap()
}

#[test]
fn freeze_is_opt_in_for_container_jobs() {
    assert!(!gate_file().job("gate").unwrap().freeze);
    for (key, ready) in [("freeze = false", false), ("freeze = true", true)] {
        let text = without("unused") + key;
        assert_eq!(
            JobFile::parse(&text).unwrap().job("gate").unwrap().freeze,
            ready
        );
    }
    assert!(JobFile::parse(&(GATE.to_owned() + "\nfreeze = true\n")).is_err());
}

#[test]
fn rerun_on_loss_declarations_are_optional_for_container_and_models() {
    let text = GATE
        .replace("cpus = 8", "rerun_on_loss = true\ncpus = 8")
        .replace("kind = \"tla\"", "kind = \"tla\"\nrerun_on_loss = true");
    let file = JobFile::parse(&text).unwrap();
    assert!(file.rerun_on_loss("gate").unwrap());
    assert!(!file.rerun_on_loss("test").unwrap());
    assert!(file.rerun_on_loss("model").unwrap());
    assert!(file.rerun_on_loss("unknown").is_err());
    let saved = JobFile::parse_saved(
        "[jobs.model]\nkind='quint'\nrerun_on_loss=true\nmodel='Spec.qnt'\n\
         module='Spec'\ninit='init'\nstep='step'\ninvariants=['safe']\n",
    )
    .unwrap();
    assert!(saved.rerun_on_loss("model").unwrap());
    let explicit_false = text.replace("true", "false");
    assert!(!JobFile::parse(&explicit_false)
        .unwrap()
        .rerun_on_loss("gate")
        .unwrap());
    assert!(JobFile::parse(&text.replace("true", "'true'")).is_err());
}

#[test]
fn rerun_on_loss_is_removed_from_legacy_toml_only_at_job_scope() {
    let plain = GATE.to_owned() + "\n# rerun_on_loss is optional\n";
    assert_eq!(JobFile::legacy_text(GATE).unwrap(), GATE);
    assert_eq!(JobFile::legacy_text(&plain).unwrap(), plain);
    let declared = GATE
        .replace("cpus = 8", "\"rerun_on_\\u006coss\" = false\ncpus = 8")
        .replace("kind = \"tla\"", "kind = \"tla\"\nrerun_on_loss = true")
        .replace("cpus = 4", "env = { rerun_on_loss = 'keep' }\ncpus = 4");
    let legacy = JobFile::legacy_text(&declared).unwrap();
    let expected = GATE.replace("cpus = 4", "env = { rerun_on_loss = 'keep' }\ncpus = 4");
    assert_eq!(
        JobFile::parse(&legacy).unwrap(),
        JobFile::parse(&expected).unwrap()
    );
    assert!(JobFile::legacy_text("rerun_on_loss = [").is_err());
    let no_jobs = "# rerun_on_loss\n";
    assert_eq!(JobFile::legacy_text(no_jobs).unwrap(), no_jobs);
}

#[test]
fn scratch_defaults_on_and_a_job_can_turn_it_off() {
    assert!(gate_file().job("gate").unwrap().scratch);
    let text = without("unused") + "scratch = false\n";
    assert!(!JobFile::parse(&text).unwrap().job("gate").unwrap().scratch);
}

#[test]
fn container_platforms_are_an_explicit_compatibility_contract() {
    let text = without("unused") + "platforms = ['linux/amd64', 'linux/arm64']\n";
    let file = JobFile::parse(&text).expect("a container job accepts its supported platforms");
    assert_eq!(
        file.job("gate").unwrap().platforms.as_deref(),
        Some(["linux/amd64".into(), "linux/arm64".into()].as_slice())
    );
}

/// A container job with every field but the one `omit` names, to see the error name it.
fn without(omit: &str) -> String {
    let fields = [
        ("kind", "kind = \"container\""),
        ("cpus", "cpus = 1"),
        ("memory", "memory = \"1g\""),
        ("timeout", "timeout = \"5m\""),
        ("compose", "compose = \"c.yml\""),
        ("service", "service = \"job\""),
    ];
    let body: Vec<&str> = fields
        .iter()
        .filter(|(name, _)| *name != omit)
        .map(|(_, line)| *line)
        .collect();
    format!("[jobs.gate]\n{}\n", body.join("\n"))
}

fn error_of(text: &str) -> String {
    JobFile::parse(text).unwrap_err().to_string()
}

#[test]
fn a_job_is_read_with_everything_it_declares() {
    let file = gate_file();
    let job = file.job("gate").unwrap();
    assert_eq!(job.name, "gate");
    assert_eq!(job.priority, Some(50));
    assert_eq!(job.timeout, Duration::from_mins(45));
    assert_eq!(job.resources.cpus, 8);
    assert_eq!(job.resources.memory.bytes(), 16 << 30);
    assert_eq!(job.compose, PathBuf::from("docker.compose/ci.yml"));
    assert_eq!(job.service, "job");
    assert_eq!(job.command, ["gate"]);
    assert_eq!(job.volumes, ["cargo-registry", "sccache"]);
    assert_eq!(
        job.outputs,
        [
            PathBuf::from("tmp/report.xml"),
            PathBuf::from("tmp/gate.log")
        ]
    );
    assert!(job.sidecars.is_empty());
}

#[test]
fn what_a_job_may_leave_out_has_a_default() {
    let file = gate_file();
    let job = file.job("test").unwrap();
    assert_eq!(job.priority, None);
    assert_eq!(job.command, [] as [String; 0]);
    assert_eq!(job.volumes, [] as [String; 0]);
    assert_eq!(job.outputs, [] as [PathBuf; 0]);
}

#[test]
fn a_job_accepts_a_string_environment_without_printing_values() {
    let text =
        without("") + "[jobs.gate.env]\nTAG = 'private-tag'\nRUN = '${WRQ_JOB_ID}'\nEMPTY = ''\n";
    let file = JobFile::parse(&text).unwrap();
    assert!(!format!("{file:?}").contains("private-tag"));
    let job = file.job("gate").unwrap();
    assert_eq!(job.env.values().get("TAG").unwrap(), "private-tag");
    assert_eq!(job.env.values().get("EMPTY").unwrap(), "");
    assert_eq!(
        job.env.for_job("job-42").values().get("RUN").unwrap(),
        "job-42"
    );
    assert_eq!(
        job.env
            .for_job("job-42")
            .values()
            .get("WRQ_JOB_ID")
            .unwrap(),
        "job-42"
    );
    assert!(gate_file().job("gate").unwrap().env.values().is_empty());
}

// r[verify jobs.image-declaration]
#[test]
fn the_generic_job_image_name_is_reserved() {
    let file = without("") + "[images.wrq-job]\ndockerfile = 'Dockerfile'\n";
    assert!(error_of(&file).contains("invalid image name `wrq-job`"));
}

// r[verify jobs.env-validation]
#[test]
fn environment_refusals_name_fields_without_values() {
    for name in ["", "WRQ_JOB_ID", "WRQ_PRIVATE", "9NAME", "A-B", "A=B", "é"] {
        let text = without("") + &format!("[jobs.gate.env]\n'{name}' = 'private-tag'\n");
        let error = error_of(&text);
        assert!(error.contains("environment name"), "{error}");
        assert!(!error.contains("private-tag"), "{error}");
    }
    for value in [
        "42",
        "['private-tag']",
        "{ key = 'private-tag' }",
        "true",
        "\"private-tag\\u0000\"",
    ] {
        let error = error_of(&(without("") + &format!("[jobs.gate.env]\nTOKEN = {value}\n")));
        assert!(error.contains("TOKEN"), "{error}");
        assert!(!error.contains("private-tag"), "{error}");
    }
    let error = error_of(&(without("") + "env = 'private-tag'\n"));
    assert!(error.contains("env must be a string table"), "{error}");
    assert!(!error.contains("private-tag"), "{error}");
    // Even a TOML syntax fault must not quote the offending source line.
    let error = error_of(&(without("") + "env = { TOKEN = 'private-tag' INVALID }\n"));
    assert!(!error.contains("private-tag"), "{error}");
    let file =
        JobFile::parse(&(without("") + "env = { _lower2 = '${OTHER} $literal' }\n")).unwrap();
    assert_eq!(
        file.job("gate")
            .unwrap()
            .env
            .for_job("j")
            .values()
            .get("_lower2")
            .unwrap(),
        "${OTHER} $literal"
    );
}

// r[verify jobs.env-validation]
#[test]
fn environment_cannot_change_docker_daemon_or_client_selection() {
    for name in [
        "DOCKER_HOST",
        "DOCKER_CONTEXT",
        "DOCKER_CONFIG",
        "DOCKER_TLS_VERIFY",
        "DOCKER_CERT_PATH",
        "DOCKER_API_VERSION",
        "HOME",
        "PATH",
    ] {
        let error =
            error_of(&(without("") + &format!("env = {{ {name} = 'private-control-value' }}\n")));
        assert!(error.contains(name), "{error}");
        assert!(error.contains("controls Docker"), "{error}");
        assert!(!error.contains("private-control-value"), "{error}");
    }
}

// r[verify jobs.sidecar-caps]
#[test]
fn a_jobs_resources_are_its_quota_and_sidecars_do_not_add_to_it() {
    let file = gate_file();
    let quota = file.job("test").unwrap().resources;
    assert_eq!((quota.cpus, quota.memory.bytes()), (4, 8 << 30));
    let alone = file.job("gate").unwrap().resources;
    assert_eq!((alone.cpus, alone.memory.bytes()), (8, 16 << 30));
}

#[test]
fn a_sidecar_that_declares_nothing_is_valid_and_one_that_declares_a_cap_keeps_it() {
    let text = without("cpus") + "cpus = 2\n[jobs.gate.sidecars.db]\n[jobs.gate.sidecars.cache]\nmemory = '512m'\n[jobs.gate.sidecars.pg]\ncpus = 2\n";
    let job = JobFile::parse(&text).unwrap().job("gate").unwrap().clone();
    assert_eq!(job.sidecars["db"], crate::SidecarCap::default());
    assert_eq!(
        job.sidecars["cache"].memory.map(Memory::bytes),
        Some(512 << 20)
    );
    assert_eq!(job.sidecars["cache"].cpus, None);
    assert_eq!(job.sidecars["pg"].cpus, Some(2));
    assert_eq!(job.resources.cpus, 2);
}

// r[verify jobs.sidecar-caps]
#[test]
fn a_sidecar_cpu_cap_above_the_job_quota_is_refused() {
    let text = GATE.replace("cpus = 2\nmemory = \"4g\"", "cpus = 5\nmemory = \"4g\"");
    assert_eq!(
        error_of(&text),
        "`jobs.test.sidecars.db.cpus` (5) exceeds the job's `cpus` (4)"
    );
}

// r[verify jobs.sidecar-caps]
#[test]
fn a_sidecar_memory_cap_above_the_job_quota_is_refused() {
    let text = GATE.replace("memory = \"4g\"", "memory = \"9g\"");
    assert_eq!(
        error_of(&text),
        "`jobs.test.sidecars.db.memory` (9663676416 bytes) exceeds the job's `memory` (8589934592 bytes)"
    );
}

#[test]
fn a_sidecar_cap_of_no_cpu_is_refused_and_a_jobs_own_fields_are_still_required() {
    let text = without("") + "[jobs.gate.sidecars.db]\ncpus = 0\n";
    assert_eq!(
        error_of(&text),
        "`jobs.gate.sidecars.db.cpus` must be at least 1"
    );
    let message = error_of(&without("memory"));
    assert!(
        message.contains("`jobs.gate.memory` is missing"),
        "{message}"
    );
}

// r[verify jobs.container-request]
#[test]
fn a_job_without_cpus_memory_or_a_timeout_is_refused_naming_the_field() {
    for field in ["cpus", "memory", "timeout"] {
        let message = error_of(&without(field));
        assert!(
            message.contains(&format!("`jobs.gate.{field}` is missing")),
            "{field}: {message}"
        );
    }
}

// r[verify jobs.container-request]
#[test]
fn a_job_without_its_compose_file_or_service_or_kind_is_refused_naming_the_field() {
    for field in ["compose", "service", "kind"] {
        let message = error_of(&without(field));
        assert!(
            message.contains(&format!("`jobs.gate.{field}` is missing")),
            "{field}: {message}"
        );
    }
}

#[test]
fn a_job_that_asks_for_no_cpu_is_refused() {
    let text = without("cpus") + "cpus = 0\n";
    assert_eq!(error_of(&text), "`jobs.gate.cpus` must be at least 1");
}

#[test]
fn a_sidecar_cannot_be_the_jobs_own_service() {
    let text = without("") + "[jobs.gate.sidecars.job]\ncpus = 1\nmemory = \"1g\"\n";
    assert_eq!(
        error_of(&text),
        "`jobs.gate.sidecars.job` declares the job's own service as a sidecar: it shares the job's `cpus` and `memory` already"
    );
}

#[test]
fn a_misspelt_field_is_refused_rather_than_ignored() {
    let message = error_of(&(without("") + "cpu = 4\n"));
    assert!(message.starts_with("job `gate`:"), "{message}");
    assert!(message.contains("unknown field `cpu`"), "{message}");
    assert!(
        message.lines().nth(1).is_some_and(|line| {
            line.starts_with("Check the spelling, or update your wrq client")
        }),
        "{message}"
    );

    let message = error_of("[job.gate]\nkind = \"container\"\n");
    assert!(message.contains("unknown field `job`"), "{message}");
    assert!(message.contains("update your wrq client"), "{message}");

    let message = error_of(&(without("") + "[jobs.gate.sidecars.db]\ncpu = 4\n"));
    assert!(message.contains("unknown field `cpu`"), "{message}");
    assert!(
        message.contains("in `sidecars.db`\nCheck the spelling, or update your wrq client"),
        "{message}"
    );
}

#[test]
fn a_bad_unit_names_the_job_and_the_text() {
    let message =
        error_of(&without("memory").replace("[jobs.gate]", "[jobs.gate]\nmemory = \"lots\""));
    assert!(message.starts_with("job `gate`:"), "{message}");
    assert!(message.contains("`lots` is not a memory size"), "{message}");
    let message =
        error_of(&without("timeout").replace("[jobs.gate]", "[jobs.gate]\ntimeout = \"soon\""));
    assert!(message.contains("`soon` is not a timeout"), "{message}");
}

#[test]
fn a_kind_that_does_not_exist_is_refused() {
    let message = error_of("[jobs.gate]\nkind = \"vm\"\n");
    assert!(message.contains("unknown variant `vm`"), "{message}");
    assert!(!message.contains("update your wrq client"), "{message}");
}

#[test]
fn a_file_that_is_not_toml_is_refused() {
    let message = error_of("[jobs.gate");
    assert!(message.starts_with("the job file is invalid:"), "{message}");
    assert!(!message.contains("update your wrq client"), "{message}");
}

#[test]
fn an_empty_file_lists_no_jobs() {
    let file = JobFile::parse("").unwrap();
    let message = file.job("gate").unwrap_err().to_string();
    assert_eq!(message, "no job `gate` in the job file; it has: ");
}

#[test]
fn an_unknown_job_lists_the_known_ones() {
    let message = gate_file().job("gat").unwrap_err().to_string();
    assert_eq!(
        message,
        "no job `gat` in the job file; it has: gate, model, test"
    );
}

#[test]
fn a_job_of_another_kind_is_listed_but_cannot_be_run_yet() {
    let file = gate_file();
    assert!(matches!(
        file.job("model"),
        Err(JobFileError::UnsupportedKind { kind: "tla", .. })
    ));
    assert_eq!(
        file.job("model").unwrap_err().to_string(),
        "job `model` is a tla job, and only container jobs can be run so far"
    );
    assert_eq!(file.job("gate").unwrap().name, "gate");
}

#[test]
fn every_kind_has_the_name_the_file_uses() {
    assert_eq!(Kind::Container.as_str(), "container");
    assert_eq!(Kind::Tla.as_str(), "tla");
    assert_eq!(Kind::Quint.as_str(), "quint");
}

#[test]
fn tools_declaration_requires_a_container_and_a_boolean() {
    let container = "[jobs.x]\nkind='container'\ncpus=1\nmemory='1g'\ntimeout='1m'\ncompose='c.yml'\nservice='job'\n";
    let error = JobFile::parse(&format!("{container}tools='yes'\n"))
        .unwrap_err()
        .to_string();
    assert!(error.contains("boolean"), "{error}");
    assert!(
        JobFile::parse(&format!("{container}tools=true\n"))
            .unwrap()
            .job("x")
            .unwrap()
            .tools
    );
    for kind in ["tla", "quint"] {
        let error = JobFile::parse(&format!("[jobs.x]\nkind='{kind}'\ntools=true\n"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("tools"), "{error}");
    }
}

fn clamp(declared: Duration, cap: Duration) -> Duration {
    let file = gate_file();
    let job = ContainerJob {
        timeout: declared,
        ..file.job("gate").unwrap().clone()
    };
    job.timeout_under(cap)
}

// r[verify jobs.container-request]
#[test]
fn a_host_cap_clamps_a_longer_timeout_and_leaves_a_shorter_one() {
    let hour = Duration::from_hours(1);
    let day = Duration::from_hours(24);
    assert_eq!(clamp(day, hour), hour);
    assert_eq!(clamp(hour, day), hour);
    assert_eq!(clamp(hour, hour), hour);
}

fn finder<'a>(files: &'a [&'a str]) -> impl Fn(&Path) -> bool + 'a {
    move |path| files.iter().any(|file| path == Path::new(file))
}

#[test]
fn the_default_job_file_is_found_in_the_current_directory() {
    let found = find_job_file(
        Path::new("/repo/sub"),
        Path::new("/repo"),
        finder(&["/repo/sub/.wrq.toml", "/repo/.wrq.toml"]),
    );
    assert_eq!(found, Some(PathBuf::from("/repo/sub/.wrq.toml")));
}

#[test]
fn the_default_job_file_is_found_in_the_nearest_parent() {
    let found = find_job_file(
        Path::new("/repo/a/b/c"),
        Path::new("/repo"),
        finder(&["/repo/a/.wrq.toml", "/repo/.wrq.toml"]),
    );
    assert_eq!(found, Some(PathBuf::from("/repo/a/.wrq.toml")));
    assert_eq!(JOB_FILE_NAME, ".wrq.toml");
}

#[test]
fn the_search_reaches_the_git_root_and_stops_there() {
    let at_root = find_job_file(
        Path::new("/repo/a"),
        Path::new("/repo"),
        finder(&["/repo/.wrq.toml"]),
    );
    assert_eq!(at_root, Some(PathBuf::from("/repo/.wrq.toml")));
    let above = find_job_file(
        Path::new("/repo/a"),
        Path::new("/repo"),
        finder(&["/.wrq.toml"]),
    );
    assert_eq!(above, None);
}

#[test]
fn a_directory_outside_the_git_root_finds_nothing() {
    let found = find_job_file(
        Path::new("/elsewhere"),
        Path::new("/repo"),
        finder(&["/elsewhere/.wrq.toml"]),
    );
    assert_eq!(found, None);
}
#[test]
fn tla_fields_are_checked_instead_of_ignored() {
    let error =
        JobFile::parse("[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']\nengine='typo'")
            .unwrap_err();
    assert!(error.to_string().contains("engine"), "{error}");
}
// r[verify jobs.privilege-consent]
#[test]
fn privileged_is_declared_for_each_service_and_defaults_to_false() {
    let text = "[jobs.test]\nkind='container'\ncpus=1\nmemory='128m'\ntimeout='1m'\ncompose='compose.yml'\nservice='job'\nprivileged=true\n[jobs.test.sidecars.db]\ncpus=1\nmemory='128m'\nprivileged=true\n";
    let file = crate::JobFile::parse(text).unwrap();
    assert_eq!(
        file.job("test").unwrap().privileged_services,
        std::collections::BTreeSet::from(["db".into(), "job".into()])
    );
    let file = crate::JobFile::parse(&text.replace("privileged=true", "privileged=false")).unwrap();
    assert!(file.job("test").unwrap().privileged_services.is_empty());
    let file = crate::JobFile::parse(&text.replace("privileged=true\n", "")).unwrap();
    assert!(file.job("test").unwrap().privileged_services.is_empty());
    crate::JobFile::parse(&text.replace("privileged=true", "privileged='true'")).unwrap_err();
}

#[test]
fn a_job_above_the_cap_runs_with_the_cap_as_its_quota() {
    // `test` declares 8 GiB for the job; its sidecar's 4 GiB is a cap inside it, not an addition.
    let file = gate_file();
    let job = file.job("test").unwrap();
    let capped = job.capped_to(Memory::from_bytes(6 << 30)).unwrap();
    assert_eq!(capped.resources.memory.bytes(), 6 << 30);
    assert_eq!(capped.resources.cpus, job.resources.cpus);
    assert_eq!(capped.sidecars, job.sidecars);
}

#[test]
fn a_job_within_the_cap_is_left_alone() {
    let file = gate_file();
    let job = file.job("test").unwrap();
    assert_eq!(job.capped_to(Memory::from_bytes(8 << 30)), None);
    assert_eq!(job.capped_to(Memory::from_bytes(64 << 30)), None);
}

#[test]
fn a_cap_is_described_in_words() {
    assert_eq!(
        MemoryCap {
            declared_mib: 22 << 10,
            cap_mib: 8 << 10,
            exclusive_cpu: Some(false),
            pool_alternative_mib: None,
        }
        .to_string(),
        "declared 22 GiB, capped to 8 GiB (container cap)"
    );
    assert_eq!(
        MemoryCap {
            declared_mib: 1536,
            cap_mib: 512,
            exclusive_cpu: Some(true),
            pool_alternative_mib: None,
        }
        .to_string(),
        "declared 1.5 GiB, capped to 512 MiB (exclusive-CPU cap)"
    );
}

#[test]
fn an_oom_reason_names_the_cap() {
    let cap = MemoryCap {
        declared_mib: 22 << 10,
        cap_mib: 8 << 10,
        exclusive_cpu: None,
        pool_alternative_mib: None,
    };
    assert_eq!(
        cap.oom_reason(),
        "killed at its memory limit; capped from 22 GiB by the host's container cap of 8 GiB"
    );
}
