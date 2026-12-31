use std::io;
use std::path::{Path, PathBuf};

use serde_norway::Value;

use crate::compose::{Compose, ComposeError};
use crate::compose_override::{
    compose_override, ComposeOverride, OverrideError, OverrideRequest, LABEL_HOST, LABEL_JOB,
};
use crate::job_file::{ContainerJob, JobFile};
use crate::tests_pool::TestsShare;

const DEMO_CI: &str = include_str!("../../../tests/fixtures/demo-ci.yml");
const DEMO_DB: &str = include_str!("../../../tests/fixtures/demo-db.yml");
const ROOT: &str = "/work";

/// The fixture's `gate` (the job alone) and `test` (the job and its Postgres).
const JOBS: &str = r#"
[jobs.gate]
kind = "container"
cpus = 8
memory = "16g"
timeout = "45m"
compose = "docker.compose/ci.yml"
service = "job"
command = ["gate"]
volumes = ["cargo-registry", "sccache"]

[jobs.test]
kind = "container"
cpus = 4
memory = "8g"
timeout = "20m"
compose = "docker.compose/ci.yml"
service = "job-pg"
command = ["test-pg"]

[jobs.test.sidecars.db]
cpus = 2
memory = "4g"

[jobs.dtest]
kind = "container"
cpus = 4
memory = "8g"
timeout = "30m"
compose = "docker.compose/ci.yml"
service = "job-dtest"
privileged = true
command = ["dtest"]

[jobs.dtest.sidecars.db]

[jobs.bare]
kind = "container"
cpus = 1
memory = "1g"
timeout = "1m"
compose = "docker.compose/ci.yml"
service = "job"

[jobs.stray]
kind = "container"
cpus = 1
memory = "1g"
timeout = "1m"
compose = "docker.compose/ci.yml"
service = "job"

[jobs.stray.sidecars.db]
cpus = 1
memory = "1g"

[jobs.missing]
kind = "container"
cpus = 1
memory = "1g"
timeout = "1m"
compose = "docker.compose/ci.yml"
service = "job-pg"
"#;

fn demo() -> Compose {
    let files = [
        ("docker.compose/ci.yml", DEMO_CI),
        ("docker.compose/db.yml", DEMO_DB),
    ];
    from_files(&files, "docker.compose/ci.yml")
}

fn from_files(files: &[(&str, &str)], main: &str) -> Compose {
    let files: Vec<(PathBuf, String)> = files
        .iter()
        .map(|(path, text)| (Path::new(ROOT).join(path), (*text).to_owned()))
        .collect();
    let read = move |path: &Path| {
        files
            .iter()
            .find(|(known, _)| known == path)
            .map(|(_, text)| text.clone())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such file"))
    };
    Compose::load(Path::new(ROOT), Path::new(main), &read).unwrap()
}

fn job_named(name: &str) -> ContainerJob {
    JobFile::parse(JOBS).unwrap().job(name).unwrap().clone()
}

fn generate(
    compose: &Compose,
    job: &str,
    cpu_ids: &[u32],
    args: &[&str],
) -> Result<ComposeOverride, OverrideError> {
    let job = job_named(job);
    let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
    compose_override(&OverrideRequest {
        job: &job,
        compose,
        job_id: "4f2a",
        project_name: "wrq-short",
        host: "host1",
        cpu_ids,
        args: &args,
        tests_pool: None,
    })
}

fn yaml(text: &str) -> Value {
    serde_norway::from_str(text).unwrap()
}

fn rendered(override_: &ComposeOverride) -> Value {
    yaml(&override_.to_yaml().unwrap())
}

// r[verify jobs.tools-volume]
#[test]
fn tools_mount_reaches_every_started_service() {
    let text = JOBS.replace("[jobs.test]\n", "[jobs.test]\ntools = true\n");
    let job = JobFile::parse(&text).unwrap().job("test").unwrap().clone();
    let compose = demo();
    let result = compose_override(&OverrideRequest {
        job: &job,
        compose: &compose,
        job_id: "4f2a",
        project_name: "wrq-short",
        host: "host1",
        cpu_ids: &[1, 2, 3, 4],
        args: &[],
        tests_pool: None,
    })
    .unwrap()
    .to_yaml()
    .unwrap();
    let value = yaml(&result);
    for service in ["job-pg", "db"] {
        assert!(value["services"][service]["volumes"]
            .as_sequence()
            .unwrap()
            .iter()
            .any(|v| v["source"] == "wrq-tools" && v["target"] == "/opt/wrq/tools"));
        let env = &value["services"][service]["environment"];
        for key in [
            "MISE_DATA_DIR",
            "MISE_CACHE_DIR",
            "MISE_STATE_DIR",
            "RUSTUP_HOME",
            "CARGO_HOME",
        ] {
            assert!(env.get(key).is_none());
        }
        assert_eq!(env["QUINT_HOME"], "/opt/wrq/tools/quint");
        assert_eq!(
            value["services"][service]["environment"]["WRQ_TOOLS_MAX_BYTES"],
            "42949672960"
        );
    }
    assert_eq!(value["volumes"]["wrq-tools"]["external"], true);
    let mut job = job;
    job.tools_max_bytes = 10 * 1024 * 1024 * 1024;
    let configured = compose_override(&OverrideRequest {
        job: &job,
        compose: &compose,
        job_id: "4f2a",
        project_name: "wrq-short",
        host: "host1",
        cpu_ids: &[1, 2, 3, 4],
        args: &[],
        tests_pool: None,
    })
    .unwrap()
    .to_yaml()
    .unwrap();
    let value = yaml(&configured);
    for service in ["job-pg", "db"] {
        assert_eq!(
            value["services"][service]["environment"]["WRQ_TOOLS_MAX_BYTES"],
            "10737418240"
        );
    }
}

#[test]
fn tools_renderings_agree_and_unrequested_jobs_are_unchanged() {
    let mount = crate::tools_volume::compose_mount();
    let option = crate::tools_volume::container_option(crate::tools_volume::DEFAULT_MAX_BYTES);
    assert!(option.contains(&format!(
        "{}:{}",
        mount["source"].as_str().unwrap(),
        mount["target"].as_str().unwrap()
    )));
    assert!(option.contains(&crate::tools_volume::DEFAULT_MAX_BYTES.to_string()));
    assert_eq!(crate::tools_volume::labels(123)["wrq.persistent"], "true");
    let result = generate(&demo(), "test", &[1, 2, 3, 4], &[])
        .unwrap()
        .to_yaml()
        .unwrap();
    assert!(!result.contains("wrq-tools"));
    assert!(!result.contains("WRQ_TOOLS_MAX_BYTES"));
}

#[test]
fn the_gate_job_of_demo_ci_file_gets_its_cpus_memory_and_labels() {
    let override_ = generate(&demo(), "gate", &[4, 5, 6, 7, 8, 9, 10, 11], &[]).unwrap();
    let expected = "
services:
  job:
    cpuset: 4-11
    cpus: 8
    mem_limit: 17179869184
    image: wrq-short-job:built
    command: [gate]
    labels:
      wrq.job: 4f2a
      wrq.host: host1
      wrq.managed: 'true'
      wrq.component: job
    build:
      labels:
        wrq.image.job: 4f2a
        wrq.image.host: host1
        wrq.managed: 'true'
        wrq.component: job
networks:
  default:
    labels:
      wrq.job: 4f2a
      wrq.host: host1
      wrq.managed: 'true'
      wrq.component: job
volumes:
  exchange:
    labels:
      wrq.job: 4f2a
      wrq.host: host1
      wrq.managed: 'true'
      wrq.component: job
";
    assert_eq!(rendered(&override_), yaml(expected));
}

#[test]
fn a_sidecar_shares_the_jobs_cpus_and_its_declared_cap_stays_inside_the_quota() {
    let override_ = generate(&demo(), "test", &[0, 1, 2, 3], &[]).unwrap();
    let doc = rendered(&override_);
    let services = &doc["services"];
    assert_eq!(services["job-pg"]["cpuset"], yaml("0-3"));
    assert_eq!(services["job-pg"]["cpus"], yaml("4"));
    assert_eq!(services["job-pg"]["mem_limit"], yaml("8589934592"));
    // `db` declares 2 CPUs and 4 GiB: a cap inside the job's 4 CPUs and 8 GiB, not an addition.
    assert_eq!(services["db"]["cpuset"], yaml("0-3"));
    assert_eq!(services["db"]["cpus"], yaml("2"));
    assert_eq!(services["db"]["mem_limit"], yaml("4294967296"));
    // The sidecar runs no command of the job's.
    assert!(services["db"].get("command").is_none());
    assert_eq!(services["job-pg"]["command"], yaml("[test-pg]"));
    // Nothing else of the file is started or limited: its `job` service is not part of this job.
    assert!(services.get("job").is_none());
}

#[test]
fn every_service_the_job_starts_is_labelled_with_the_job_id_and_host() {
    let override_ = generate(&demo(), "test", &[0, 1, 2, 3], &[]).unwrap();
    let doc = rendered(&override_);
    for service in ["job-pg", "db"] {
        assert_eq!(doc["services"][service]["labels"][LABEL_JOB], yaml("4f2a"));
        assert_eq!(
            doc["services"][service]["labels"][LABEL_HOST],
            yaml("host1")
        );
    }
    assert_eq!((LABEL_JOB, LABEL_HOST), ("wrq.job", "wrq.host"));
}

#[test]
fn the_cpus_given_are_sorted_and_written_as_ranges() {
    let override_ = generate(&demo(), "test", &[10, 2, 3, 8], &[]).unwrap();
    let doc = rendered(&override_);
    assert_eq!(doc["services"]["job-pg"]["cpuset"], yaml("\"2-3,8,10\""));
    assert_eq!(doc["services"]["db"]["cpuset"], yaml("\"2-3,8,10\""));
    let single = generate(&demo(), "bare", &[7], &[]).unwrap();
    assert_eq!(
        rendered(&single)["services"]["job"]["cpuset"],
        yaml("\"7\"")
    );
}

// r[verify jobs.cpu-quota]
#[test]
fn every_service_is_pinned_to_all_of_the_jobs_cpus() {
    let override_ = generate(&demo(), "test", &[3, 4, 5, 6], &[]).unwrap();
    let doc = rendered(&override_);
    assert_eq!(doc["services"]["job-pg"]["cpuset"], yaml("3-6"));
    assert_eq!(doc["services"]["db"]["cpuset"], yaml("3-6"));
}

#[test]
fn arguments_after_the_dashes_are_appended_to_the_command() {
    let override_ = generate(
        &demo(),
        "gate",
        &[0, 1, 2, 3, 4, 5, 6, 7],
        &["package(demo-store)", "-v"],
    )
    .unwrap();
    assert_eq!(
        rendered(&override_)["services"]["job"]["command"],
        yaml("[gate, package(demo-store), -v]")
    );
}

#[test]
fn a_job_with_no_command_and_no_arguments_leaves_the_services_own() {
    let override_ = generate(&demo(), "bare", &[0], &[]).unwrap();
    assert!(rendered(&override_)["services"]["job"]
        .get("command")
        .is_none());
}

#[test]
fn arguments_for_a_job_with_no_command_are_refused() {
    let err = generate(&demo(), "bare", &[0], &["x"]).unwrap_err();
    assert!(matches!(err, OverrideError::ArgsWithoutCommand { .. }));
    assert_eq!(
        err.to_string(),
        "arguments were given, but job `bare` declares no `command` to append them to"
    );
}

#[test]
fn fewer_cpus_than_the_job_asks_for_are_refused() {
    let err = generate(&demo(), "gate", &[0, 1, 2], &[]).unwrap_err();
    assert!(matches!(
        err,
        OverrideError::CpuCount {
            needed: 8,
            assigned: 3,
            ..
        }
    ));
    assert_eq!(
        err.to_string(),
        "job `gate` asks for 8 CPUs, and 3 were assigned"
    );
}

#[test]
fn demo_test_entry_with_sidecar_caps_runs_in_its_own_quota() {
    let sidecars = "[jobs.j.sidecars.db]\ncpus = 2\nmemory = \"3g\"\n[jobs.j.sidecars.ch]\ncpus = 2\nmemory = \"3g\"\n";
    let job_file = job_file(sidecars).replace(
        "cpus = 2\nmemory = \"2g\"\ntimeout",
        "cpus = 8\nmemory = \"8g\"\ntimeout",
    );
    let text = "services:\n  job: {depends_on: [db, ch]}\n  db: {image: busybox}\n  ch: {image: busybox}\n";
    let doc = rendered(&generate_from(&job_file, text, &[0, 1, 2, 3, 4, 5, 6, 7]).unwrap());
    for (service, cpus, memory) in [
        ("job", "8", "8589934592"),
        ("db", "2", "3221225472"),
        ("ch", "2", "3221225472"),
    ] {
        assert_eq!(doc["services"][service]["cpuset"], yaml("0-7"), "{service}");
        assert_eq!(doc["services"][service]["cpus"], yaml(cpus), "{service}");
        assert_eq!(
            doc["services"][service]["mem_limit"],
            yaml(memory),
            "{service}"
        );
    }
}

#[test]
fn a_sidecar_cap_equal_to_the_job_quota_is_kept() {
    let sidecar = "[jobs.j.sidecars.db]\ncpus = 4\nmemory = \"2048m\"\n";
    let file = job_file(sidecar).replacen("cpus = 2", "cpus = 4", 1);
    let text = "services:\n  job: {depends_on: [db]}\n  db: {image: busybox}\n";
    let doc = rendered(&generate_from(&file, text, &[0, 1, 2, 3]).unwrap());
    for service in ["job", "db"] {
        assert_eq!(doc["services"][service]["cpuset"], yaml("0-3"));
        assert_eq!(doc["services"][service]["cpus"], yaml("4"));
        assert_eq!(doc["services"][service]["mem_limit"], yaml("2147483648"));
    }
}

#[test]
fn more_cpus_than_the_quota_are_assigned_when_a_coordinator_reserved_the_sum_of_the_services() {
    // A coordinator from before one quota per job reserved 8 + 2 + 2 = 12 CPUs for the demo `test`
    // entry: the job is pinned to the lowest 8 and the others stay idle in the ledger.
    let ids: Vec<u32> = (4..16).collect();
    let doc = rendered(&generate(&demo(), "gate", &ids, &[]).unwrap());
    assert_eq!(doc["services"]["job"]["cpuset"], yaml("4-11"));
    assert_eq!(doc["services"]["job"]["cpus"], yaml("8"));
    let err = generate(&demo(), "test", &[0, 1, 2, 3, 3, 4], &[]).unwrap_err();
    assert!(matches!(err, OverrideError::DuplicateCpu { cpu: 3 }));
}

#[test]
fn a_cpu_assigned_twice_is_refused() {
    let err = generate(&demo(), "test", &[0, 1, 4, 4], &[]).unwrap_err();
    assert!(matches!(err, OverrideError::DuplicateCpu { cpu: 4 }));
    assert_eq!(err.to_string(), "CPU 4 is assigned twice");
}

#[test]
fn a_service_the_job_starts_without_a_declaration_shares_the_whole_quota() {
    let doc = rendered(&generate(&demo(), "missing", &[7], &[]).unwrap());
    let db = &doc["services"]["db"];
    assert_eq!(db["cpuset"], yaml("\"7\""));
    assert_eq!(db["cpus"], yaml("1"));
    assert_eq!(db["mem_limit"], yaml("1073741824"));
    assert_eq!(db["labels"]["wrq.job"], yaml("4f2a"));
}

// r[verify jobs.service-set]
#[test]
fn a_sidecar_the_job_does_not_start_is_refused() {
    let err = generate(&demo(), "stray", &[0, 1], &[]).unwrap_err();
    assert!(matches!(&err, OverrideError::UnusedSidecar { service, .. } if service == "db"));
    assert_eq!(
        err.to_string(),
        "`jobs.stray.sidecars.db` declares a sidecar, but starting service `job` does not start `db`"
    );
}

#[test]
fn a_service_that_is_not_in_the_compose_file_is_refused() {
    let compose = from_files(
        &[("docker.compose/ci.yml", "services: { other: {} }\n")],
        "docker.compose/ci.yml",
    );
    let err = generate(&compose, "bare", &[0], &[]).unwrap_err();
    assert!(matches!(
        err,
        OverrideError::Compose(ComposeError::NoService { .. })
    ));
}

const BIND: &str = "services:\n  job:\n    volumes:\n      - ..:/work\n";

#[test]
fn a_bind_mount_of_the_job_tree_is_refused() {
    let compose = from_files(&[("docker.compose/ci.yml", BIND)], "docker.compose/ci.yml");
    let err = generate(&compose, "bare", &[0], &[]).unwrap_err();
    assert!(matches!(&err, OverrideError::TreeBindMount { service, .. } if service == "job"));
    assert_eq!(
        err.to_string(),
        "service `job` bind-mounts /work, which is in the job tree: the tree is shipped as the build context, so build it into the image or use a named volume"
    );
}

#[test]
fn a_bind_mount_of_a_service_the_job_does_not_start_is_not_checked() {
    let text = "services:\n  job: {}\n  elsewhere:\n    volumes: [\"..:/work\"]\n";
    let compose = from_files(&[("docker.compose/ci.yml", text)], "docker.compose/ci.yml");
    generate(&compose, "bare", &[0], &[]).unwrap();
}

// r[verify jobs.privilege-limits]
#[test]
fn demo_privileged_deployment_test_job_is_limited_like_any_other() {
    // `job-dtest` extends `job-pg`, which extends `job`, and is `privileged: true`.
    let doc = rendered(&generate(&demo(), "dtest", &[0, 1, 2, 3], &[]).unwrap());
    let service = &doc["services"]["job-dtest"];
    assert_eq!(service["cpuset"], yaml("0-3"));
    assert_eq!(service["cpus"], yaml("4"));
    assert_eq!(service["mem_limit"], yaml("8589934592"));
    assert_eq!(service["command"], yaml("[dtest]"));
    // What makes it privileged, and its mounts, are left to the file.
    assert!(service.get("privileged").is_none());
    assert!(service.get("volumes").is_none());
    // `db` declares nothing: it shares the job's CPUs and memory.
    assert_eq!(doc["services"]["db"]["cpuset"], yaml("0-3"));
    assert_eq!(doc["services"]["db"]["cpus"], yaml("4"));
    assert_eq!(doc["services"]["db"]["mem_limit"], yaml("8589934592"));
    // The run's own `exchange` volume, which `job` mounts, is labelled for cleanup; the three
    // volumes that exist already are not declared.
    assert_eq!(
        doc["volumes"]["exchange"]["labels"],
        yaml("{wrq.job: 4f2a, wrq.host: host1, wrq.managed: 'true', wrq.component: job}")
    );
    assert!(doc["volumes"].get("cargo-registry").is_none());
    assert!(doc["volumes"].get("target").is_none());
}

#[test]
fn a_service_that_mounts_the_docker_socket_is_accepted() {
    let text = "services:\n  job:\n    privileged: true\n    volumes: [\"/var/run/docker.sock:/var/run/docker.sock\"]\n";
    let compose = from_files(&[("docker.compose/ci.yml", text)], "docker.compose/ci.yml");
    generate(&compose, "bare", &[0], &[]).unwrap();
}

// r[verify jobs.resource-labels]
#[test]
fn what_the_project_creates_is_labelled_and_what_exists_already_is_not() {
    let text = "services: { job: {} }\nvolumes:\n  scratch:\n  kept: { external: true }\nnetworks:\n  back:\n  shared: { external: true }\n";
    let compose = from_files(&[("docker.compose/ci.yml", text)], "docker.compose/ci.yml");
    let doc = rendered(&generate(&compose, "bare", &[0], &[]).unwrap());
    let labels = yaml("{wrq.job: 4f2a, wrq.host: host1, wrq.managed: 'true', wrq.component: job}");
    assert_eq!(doc["volumes"]["scratch"]["labels"], labels);
    assert_eq!(doc["networks"]["back"]["labels"], labels);
    assert_eq!(doc["networks"]["default"]["labels"], labels);
    assert!(doc["volumes"].get("kept").is_none());
    assert!(doc["networks"].get("shared").is_none());
}

#[test]
fn demo_external_volumes_are_not_declared_by_the_override() {
    let doc = rendered(&generate(&demo(), "gate", &[0, 1, 2, 3, 4, 5, 6, 7], &[]).unwrap());
    let volumes = doc["volumes"].as_mapping().unwrap();
    assert_eq!(volumes.len(), 1);
    assert!(volumes.contains_key("exchange"));
}

#[test]
fn the_override_is_yaml_that_reads_back_the_same() {
    let override_ = generate(&demo(), "test", &[0, 1, 2, 3], &["a: b", "'quoted'"]).unwrap();
    let text = override_.to_yaml().unwrap();
    let doc = yaml(&text);
    assert_eq!(
        doc["services"]["job-pg"]["command"],
        yaml("[\"test-pg\", \"a: b\", \"'quoted'\"]")
    );
    assert_eq!(
        doc["services"]["job-pg"]["cpuset"],
        Value::String("0-3".into())
    );
}

fn job_of(job_file: &str) -> ContainerJob {
    JobFile::parse(job_file).unwrap().job("j").unwrap().clone()
}

/// The override of a job from a job file of its own, over a compose file of its own.
fn generate_from(
    job_file: &str,
    compose_text: &str,
    cpu_ids: &[u32],
) -> Result<ComposeOverride, OverrideError> {
    let compose = from_files(&[("c.yml", compose_text)], "c.yml");
    let job = job_of(job_file);
    compose_override(&OverrideRequest {
        job: &job,
        compose: &compose,
        job_id: "4f2a",
        project_name: "wrq-short",
        host: "host1",
        cpu_ids,
        args: &[],
        tests_pool: None,
    })
}

fn job_file(sidecars: &str) -> String {
    format!(
        "[jobs.j]\nkind = \"container\"\ncpus = 2\nmemory = \"2g\"\ntimeout = \"5m\"\ncompose = \"c.yml\"\nservice = \"job\"\ncommand = [\"run\"]\n{sidecars}"
    )
}

const DB_SIDECAR: &str = "[jobs.j.sidecars.db]\ncpus = 1\nmemory = \"1g\"\n";

#[test]
fn a_sidecar_that_is_the_jobs_own_service_is_refused_not_merged_into_it() {
    let mut job = JobFile::parse(&job_file(""))
        .unwrap()
        .job("j")
        .unwrap()
        .clone();
    job.sidecars
        .insert("job".to_owned(), crate::SidecarCap::default());
    let compose = from_files(&[("c.yml", "services: { job: {} }\n")], "c.yml");
    let err = compose_override(&OverrideRequest {
        job: &job,
        compose: &compose,
        job_id: "4f2a",
        project_name: "wrq-short",
        host: "host1",
        cpu_ids: &[0, 1, 2, 3],
        args: &[],
        tests_pool: None,
    })
    .unwrap_err();
    assert!(matches!(err, OverrideError::SidecarIsService { .. }));
    assert_eq!(
        err.to_string(),
        "`jobs.j.sidecars.job` declares the job's own service as a sidecar: it shares the job's `cpus` and `memory` already"
    );
}

#[test]
fn a_service_the_job_needs_without_naming_it_is_limited_to_the_quota_or_its_declared_cap() {
    for setting in [
        "network_mode: \"service:db\"",
        "links: [db]",
        "volumes_from: [db]",
        "ipc: \"service:db\"",
    ] {
        let text = format!("services:\n  job:\n    {setting}\n  db:\n    image: busybox\n");
        let doc = rendered(&generate_from(&job_file(""), &text, &[0, 1]).unwrap());
        assert_eq!(doc["services"]["db"]["cpuset"], yaml("0-1"), "{setting}");
        assert_eq!(doc["services"]["db"]["cpus"], yaml("2"), "{setting}");
        assert_eq!(
            doc["services"]["db"]["mem_limit"],
            yaml("2147483648"),
            "{setting}"
        );
        let doc = rendered(&generate_from(&job_file(DB_SIDECAR), &text, &[0, 1]).unwrap());
        assert_eq!(doc["services"]["db"]["cpuset"], yaml("0-1"), "{setting}");
        assert_eq!(doc["services"]["db"]["cpus"], yaml("1"), "{setting}");
        assert_eq!(
            doc["services"]["db"]["mem_limit"],
            yaml("1073741824"),
            "{setting}"
        );
        assert_eq!(
            doc["services"]["db"]["labels"]["wrq.job"],
            yaml("4f2a"),
            "{setting}"
        );
    }
}

#[test]
fn a_mount_of_the_tree_in_a_service_the_job_needs_without_naming_it_is_refused() {
    let text = "services:\n  job:\n    links: [db]\n  db:\n    volumes: [\".:/data\"]\n";
    let err = generate_from(&job_file(DB_SIDECAR), text, &[0, 1, 2]).unwrap_err();
    assert!(matches!(&err, OverrideError::TreeBindMount { service, .. } if service == "db"));
}

#[test]
fn unresolved_mount_sources_are_deferred_to_the_runners_resolved_config_check() {
    let text = "services:\n  job:\n    volumes: [\"${TREE:-.}:/data\"]\n";
    generate_from(&job_file(""), text, &[0, 1]).unwrap();
    let long =
        "services:\n  job:\n    volumes:\n      - { type: bind, source: \"~/x\", target: /x }\n";
    generate_from(&job_file(""), long, &[0, 1]).unwrap();
}

#[test]
fn a_service_that_replaces_an_inherited_bind_mount_with_a_volume_is_accepted() {
    let text = "services:\n  base:\n    volumes: [\"./src:/data\"]\n  job:\n    extends: base\n    volumes: [\"cache:/data\"]\n";
    generate_from(&job_file(""), text, &[0, 1]).unwrap();
}

#[test]
fn an_external_default_network_is_left_alone() {
    let text = "services: { job: {} }\nnetworks:\n  default: { external: true, name: shared }\n";
    let doc = rendered(&generate_from(&job_file(""), text, &[0, 1]).unwrap());
    assert!(doc.get("networks").is_none());
    // Absent, it is the project's own and is labelled.
    let doc = rendered(&generate_from(&job_file(""), "services: { job: {} }\n", &[0, 1]).unwrap());
    assert!(doc["networks"].get("default").is_some());
}

#[test]
fn a_volume_with_no_name_becomes_a_labelled_volume_of_the_project() {
    let doc = rendered(&generate(&demo(), "test", &[0, 1, 2, 3], &[]).unwrap());
    let labels = yaml("{wrq.job: 4f2a, wrq.host: host1, wrq.managed: 'true', wrq.component: job}");
    // The database keeps its data at `/var/lib/postgresql` in an anonymous volume.
    assert_eq!(
        doc["services"]["db"]["volumes"],
        yaml("[{target: /var/lib/postgresql, type: volume, source: wrq-anon-db-0}]")
    );
    assert_eq!(doc["volumes"]["wrq-anon-db-0"]["labels"], labels);
    assert!(doc["services"]["job-pg"].get("volumes").is_none());
}

#[test]
fn volumes_with_no_name_are_numbered_within_their_service_and_keep_their_settings() {
    let text = "services:\n  job:\n    volumes:\n      - /a\n      - { type: volume, target: /b, read_only: true }\n      - cache:/c\n";
    let doc = rendered(&generate_from(&job_file(""), text, &[0, 1]).unwrap());
    assert_eq!(
        doc["services"]["job"]["volumes"],
        yaml(
            "[{target: /a, type: volume, source: wrq-anon-job-0}, {type: volume, target: /b, read_only: true, source: wrq-anon-job-1}]"
        )
    );
    let volumes = doc["volumes"].as_mapping().unwrap();
    assert_eq!(volumes.len(), 2);
}

#[test]
fn a_volume_name_the_file_declares_is_not_taken_for_an_anonymous_one() {
    let text = "services:\n  job:\n    volumes: [\"/data\"]\nvolumes:\n  wrq-anon-job-0: { external: true, name: important-data }\n  wrq-anon-job-1:\n";
    let doc = rendered(&generate_from(&job_file(""), text, &[0, 1]).unwrap());
    assert_eq!(
        doc["services"]["job"]["volumes"][0]["source"],
        yaml("wrq-anon-job-2")
    );
    let volumes = doc["volumes"].as_mapping().unwrap();
    // The declared external one is not touched; the declared plain one is labelled as any created volume.
    assert!(doc["volumes"]["wrq-anon-job-0"].is_null());
    assert!(volumes.contains_key("wrq-anon-job-2"));
    assert_eq!(volumes.len(), 2);
}

#[test]
fn a_capped_job_limits_every_service_to_the_cap_and_a_sidecar_cap_stays_inside_it() {
    // `test` declares 8 GiB and its Postgres a 4 GiB cap; a 6 GiB host cap lowers the quota only.
    let job = job_named("test")
        .capped_to(crate::Memory::from_bytes(6 << 30))
        .unwrap();
    let compose = demo();
    let override_ = compose_override(&OverrideRequest {
        job: &job,
        compose: &compose,
        job_id: "4f2a",
        project_name: "wrq-short",
        host: "host1",
        cpu_ids: &[0, 1, 2, 3],
        args: &[],
        tests_pool: None,
    })
    .unwrap();
    let doc = rendered(&override_);
    assert_eq!(doc["services"]["job-pg"]["mem_limit"], yaml("6442450944"));
    assert_eq!(doc["services"]["db"]["mem_limit"], yaml("4294967296"));
    let tighter = job_named("test")
        .capped_to(crate::Memory::from_bytes(3 << 30))
        .unwrap();
    let override_ = compose_override(&OverrideRequest {
        job: &tighter,
        compose: &compose,
        job_id: "4f2a",
        project_name: "wrq-short",
        host: "host1",
        cpu_ids: &[0, 1, 2, 3],
        args: &[],
        tests_pool: None,
    })
    .unwrap();
    assert_eq!(
        rendered(&override_)["services"]["db"]["mem_limit"],
        yaml("3221225472")
    );
}

fn pooled(job: &str, cpus: u32) -> Result<ComposeOverride, OverrideError> {
    pool_override(
        job,
        &TestsShare {
            ids: (16..32).collect(),
            cpus,
            lent: false,
        },
    )
}

fn pool_override(job: &str, share: &TestsShare) -> Result<ComposeOverride, OverrideError> {
    let job = job_named(job);
    compose_override(&OverrideRequest {
        job: &job,
        compose: &demo(),
        job_id: "4f2a",
        project_name: "wrq-short",
        host: "host1",
        cpu_ids: &[],
        tests_pool: Some(share),
        args: &[],
    })
}

#[test]
fn host_config_without_pool_table_gives_pool_cpuset_and_hard_quota() {
    let config = crate::HostConfig::parse(
        "[cpus]\ntla=[2]\ngeneral=[9,6,7,8]\n[memory]\ntotal='8GiB'\nreserve='1GiB'",
    )
    .unwrap();
    let pool = config.tests_pool().expect("the tests pool is always on");
    let share = TestsShare {
        ids: pool.cpus.clone(),
        cpus: 1,
        lent: false,
    };
    let doc = rendered(&pool_override("bare", &share).unwrap());
    let service = &doc["services"]["job"];
    assert_eq!(service["cpuset"], yaml("6-9"));
    assert_eq!(service["cpus"], yaml("1"));
    assert!(service.get("cpu_shares").is_none());
}

#[test]
fn a_saved_share_gets_hard_quotas_even_if_it_contains_a_retired_mode() {
    let share = serde_json::from_value(serde_json::json!({
        "ids": (16..32).collect::<Vec<_>>(), "cpus": 4, "mode": "shares"
    }))
    .unwrap();
    let doc = rendered(&pool_override("test", &share).unwrap());
    for (service, cpus) in [("job-pg", 4), ("db", 2)] {
        let service = &doc["services"][service];
        assert_eq!(service["cpuset"], yaml("16-31"));
        assert_eq!(service["cpus"], yaml(&cpus.to_string()));
        assert!(service.get("cpu_shares").is_none());
    }
}

#[test]
fn a_test_in_the_pool_gets_its_cpuset_and_a_hard_quota() {
    let doc = rendered(&pooled("test", 4).unwrap());
    for (service, cpus) in [("job-pg", 4), ("db", 2)] {
        let service = &doc["services"][service];
        assert_eq!(service["cpuset"], yaml("16-31"));
        assert_eq!(service["cpus"], yaml(&cpus.to_string()));
        assert!(service.get("cpu_shares").is_none());
    }
}

#[test]
fn a_pool_share_of_other_cpus_than_the_quota_has_is_refused() {
    assert!(matches!(
        pooled("test", 2),
        Err(OverrideError::CpuCount {
            needed: 4,
            assigned: 2,
            ..
        })
    ));
}

#[test]
fn a_sidecar_without_a_cap_gets_the_same_cpu_quota_as_the_main_service() {
    let doc = rendered(&pooled("dtest", 4).unwrap());
    for service in ["job-dtest", "db"] {
        assert_eq!(doc["services"][service]["cpus"], yaml("4"));
    }
}
