use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use crate::compose::{Compose, ComposeError, MountProblem};

const DEMO_CI: &str = include_str!("../../../tests/fixtures/demo-ci.yml");
const DEMO_DB: &str = include_str!("../../../tests/fixtures/demo-db.yml");
const ROOT: &str = "/work";

// r[verify jobs.tmpfs-size]
#[test]
fn tmpfs_counts_started_services_inheritance_and_both_mount_forms() {
    let compose = load(
        "services:\n  base:\n    tmpfs: ['/cache:size=2M,mode=0755']\n  job:\n    extends: base\n    depends_on: [db]\n    tmpfs: ['/cache:size=2M,mode=0755', '/target:size=1g']\n    volumes: [{type: tmpfs, target: /tiny, tmpfs: {size: 512}}]\n  db:\n    tmpfs: '/data:size=4k'\n    volumes: [{type: tmpfs, target: /logs, tmpfs: {size: '1mb'}}]\n  unused:\n    tmpfs: /no-size\n",
    )
    .unwrap();
    assert_eq!(
        compose.tmpfs_bytes("job").unwrap(),
        (1 << 30) + (3 << 20) + 4096 + 512
    );
    assert!(matches!(
        compose.tmpfs_bytes("missing"),
        Err(ComposeError::NoService { .. })
    ));
    let replaced = load(
        "services:\n  base:\n    volumes: [{type: tmpfs, target: /data}]\n  job:\n    extends: base\n    volumes: ['/run/data:/data']\n",
    )
    .unwrap();
    assert_eq!(replaced.tmpfs_bytes("job").unwrap(), 0);
}

// r[verify jobs.tmpfs-size]
#[test]
fn tmpfs_needs_one_positive_literal_size_per_mount() {
    for mount in [
        "tmpfs: /data",
        "tmpfs: '/data:size=0'",
        "tmpfs: '/data:size=50%'",
        "tmpfs: '/data:size=${SIZE:-1g}'",
        "tmpfs: '/data:size=1m,size=2m'",
        "tmpfs: '/data:size=1m,nr_blocks=50'",
        "tmpfs: '/data:size=18446744073709551616'",
        "volumes: [{type: tmpfs, target: /data}]",
        "volumes: [{type: tmpfs, target: /data, tmpfs: {size: '0'}}]",
        "volumes: [{type: tmpfs, target: /data, tmpfs: {size: '${SIZE}'}}]",
        "volumes: [{type: '${TYPE}', target: /data}]",
    ] {
        let compose = load(&format!("services:\n  job:\n    {mount}\n")).unwrap();
        let error = compose.tmpfs_bytes("job").unwrap_err().to_string();
        assert!(
            error.contains("service `job` tmpfs at `/data` needs a positive literal size="),
            "{error}"
        );
    }
    let too_large =
        load("services: {job: {tmpfs: ['/data:size=18446744073709551615', '/more:size=1']}}")
            .unwrap();
    assert!(too_large
        .tmpfs_bytes("job")
        .unwrap_err()
        .to_string()
        .contains("total tmpfs size is too large"));
}

// r[verify jobs.service-set]
#[test]
fn includes_are_refused_instead_of_skipping_service_and_mount_validation() {
    for include in ["[sub/compose.yml]", "[{path: sub/compose.yml}]", "[]"] {
        let error = load(&format!("include: {include}\nservices: {{ a: {{}} }}\n")).unwrap_err();
        assert!(error.to_string().contains("include"), "{error}");
    }
}

// r[verify jobs.privilege-selectors]
#[test]
fn privileged_inheritance_requires_literal_file_and_service_selectors() {
    for extends in [
        "{file: '${BASE}.yml', service: base}",
        "{file: '$BASE.yml', service: base}",
        "{file: '$${BASE}.yml', service: base}",
        "{file: '${BASE}/../base.yml', service: base}",
        "{service: '${SERVICE}'}",
        "'${SERVICE}'",
    ] {
        let text = format!("services: {{job: {{extends: {extends}}}}}\n");
        let error = load(&text).unwrap_err().to_string();
        assert!(error.contains("interpolation is not supported"), "{error}");
    }
}

// r[verify jobs.privilege-resolution]
#[test]
fn privileged_services_follow_extends_and_only_started_services_count() {
    let compose = demo();
    assert_eq!(compose.privileged_services("job").unwrap(), BTreeSet::new());
    assert_eq!(
        compose.privileged_services("job-dtest").unwrap(),
        BTreeSet::from(["job-dtest".into()])
    );
    let compose = load("services:\n  base: {privileged: true}\n  child: {extends: base}\n  plain: {extends: base, privileged: false}\n  job: {depends_on: [child]}\n").unwrap();
    assert_eq!(
        compose.privileged_services("job").unwrap(),
        BTreeSet::from(["child".into()])
    );
    assert!(compose.privileged_services("plain").unwrap().is_empty());
    compose.privileged_services("absent").unwrap_err();
    for value in ["'true'", "'${PRIVILEGED}'", "[]", "null"] {
        let error = load(&format!("services:\n  job: {{privileged: {value}}}\n")).unwrap_err();
        assert!(error.to_string().contains("privileged"));
    }
}

// r[verify jobs.privilege-resolution]
#[test]
fn privileged_services_resolve_yaml_merges() {
    let compose =
        load("x-base: &base {privileged: true}\nservices:\n  job: {<<: *base}\n").unwrap();
    assert_eq!(
        compose.privileged_services("job").unwrap(),
        BTreeSet::from(["job".into()])
    );
    let compose = load(
        "x-base: &base {privileged: true}\nservices:\n  job: {<<: *base, privileged: false}\n",
    )
    .unwrap();
    assert_eq!(compose.privileged_services("job").unwrap(), BTreeSet::new());
    load("services:\n  job: {<<: 42}\n").unwrap_err();
    let error = load(
        "x-base: &base {privileged: true}\nx-mid: &mid {<<: *base}\nservices:\n  job: {<<: *mid}\n",
    )
    .unwrap_err();
    assert!(error.to_string().contains("nested YAML merge keys"));
}

// r[verify jobs.bind-sources]
#[test]
fn nested_compose_and_extended_mounts_are_checked_against_the_whole_job_tree() {
    for mount in [".:/data", "..:/data", "../src:/data"] {
        let text = format!("services:\n  a:\n    volumes: ['{mount}']\n");
        let read = reader(&[("docker.compose/ci.yml", &text)]);
        let compose =
            Compose::load(Path::new(ROOT), Path::new("docker.compose/ci.yml"), &read).unwrap();
        assert!(tree_bind(&compose, "a").unwrap().1.starts_with(ROOT));
    }
    let read = reader(&[
        (
            "docker.compose/ci.yml",
            "services:\n  a:\n    extends: {file: ../shared/base.yml, service: base}\n",
        ),
        (
            "shared/base.yml",
            "services:\n  base:\n    volumes: ['../src:/data']\n",
        ),
    ]);
    let compose =
        Compose::load(Path::new(ROOT), Path::new("docker.compose/ci.yml"), &read).unwrap();
    assert_eq!(tree_bind(&compose, "a").unwrap().1, Path::new("/work/src"));
}

/// A reader over files held in memory, named by their path from the job tree root.
fn reader(files: &[(&str, &str)]) -> impl Fn(&Path) -> io::Result<String> {
    let files: Vec<(PathBuf, String)> = files
        .iter()
        .map(|(path, text)| (Path::new(ROOT).join(path), (*text).to_owned()))
        .collect();
    move |path| {
        files
            .iter()
            .find(|(known, _)| known == path)
            .map(|(_, text)| text.clone())
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such file"))
    }
}

fn load(main: &str) -> Result<Compose, ComposeError> {
    Compose::load(
        Path::new(ROOT),
        Path::new("c.yml"),
        &reader(&[("c.yml", main)]),
    )
}

fn demo() -> Compose {
    let read = reader(&[
        ("docker.compose/ci.yml", DEMO_CI),
        ("docker.compose/db.yml", DEMO_DB),
    ]);
    Compose::load(Path::new(ROOT), Path::new("docker.compose/ci.yml"), &read).unwrap()
}

fn names(set: &BTreeSet<String>) -> Vec<&str> {
    set.iter().map(String::as_str).collect()
}

/// The first mount among what `service` starts that cannot be allowed.
fn problem(compose: &Compose, service: &str) -> Option<(String, MountProblem)> {
    let started = compose.started_by(service).unwrap();
    compose
        .mount_problem(&started)
        .map(|(service, problem)| (service.to_owned(), problem))
}

/// The first bind mount of the job tree among what `service` starts.
fn tree_bind(compose: &Compose, service: &str) -> Option<(String, PathBuf)> {
    match problem(compose, service)? {
        (service, MountProblem::InTree(path)) => Some((service, path)),
        (_, other) => panic!("not a bind mount of the tree: {other:?}"),
    }
}

#[test]
fn demo_ci_file_loads_with_its_extended_db_file() {
    let compose = demo();
    assert_eq!(
        compose.services().collect::<Vec<_>>(),
        ["db", "job", "job-dtest", "job-pg"]
    );
}

#[test]
fn a_service_starts_what_it_depends_on_and_nothing_else() {
    let compose = demo();
    assert_eq!(names(&compose.started_by("job").unwrap()), ["job"]);
    assert_eq!(names(&compose.started_by("db").unwrap()), ["db"]);
    assert_eq!(
        names(&compose.started_by("job-pg").unwrap()),
        ["db", "job-pg"]
    );
    assert_eq!(
        names(&compose.started_by("job-dtest").unwrap()),
        ["db", "job-dtest"]
    );
}

// r[verify jobs.service-set]
#[test]
fn what_a_service_starts_follows_depends_on_through_its_dependencies() {
    let compose = load(
        "services:\n  a: { depends_on: [b] }\n  b: { depends_on: { c: { condition: service_healthy } } }\n  c: {}\n  d: {}\n",
    )
    .unwrap();
    assert_eq!(names(&compose.started_by("a").unwrap()), ["a", "b", "c"]);
}

#[test]
fn a_dependency_cycle_ends() {
    let compose = load("services:\n  a: { depends_on: [b] }\n  b: { depends_on: [a] }\n").unwrap();
    assert_eq!(names(&compose.started_by("a").unwrap()), ["a", "b"]);
}

#[test]
fn a_service_that_is_not_in_the_file_is_an_error() {
    let compose = demo();
    let err = compose.started_by("nope").unwrap_err();
    assert!(matches!(&err, ComposeError::NoService { service, .. } if service == "nope"));
    assert_eq!(
        err.to_string(),
        "/work/docker.compose/ci.yml has no service `nope`"
    );
}

#[test]
fn a_dependency_that_is_not_in_the_file_is_an_error() {
    let compose = load("services:\n  a: { depends_on: [ghost] }\n").unwrap();
    assert!(matches!(
        compose.started_by("a"),
        Err(ComposeError::NoService { service, .. }) if service == "ghost"
    ));
}

#[test]
fn the_volumes_the_project_creates_are_the_declared_ones_that_are_not_external() {
    let compose = demo();
    // `exchange` is the run's own; the three others exist already.
    assert_eq!(compose.created_volumes(), ["exchange"]);
    assert_eq!(compose.created_networks(), [] as [String; 0]);
    let compose = load(
        "services: { a: {} }\nvolumes:\n  scratch:\n  kept: { external: true }\n  old: { external: { name: x } }\n  fresh: { driver: local }\nnetworks:\n  back: {}\n  shared: { external: true }\n",
    )
    .unwrap();
    assert_eq!(compose.created_volumes(), ["fresh", "scratch"]);
    assert_eq!(compose.created_networks(), ["back"]);
}

#[test]
fn demo_ci_file_has_no_mount_to_refuse() {
    let compose = demo();
    for service in ["job", "job-pg", "job-dtest", "db"] {
        assert_eq!(problem(&compose, service), None, "{service}");
    }
}

fn bind(volume: &str) -> Option<(String, PathBuf)> {
    let text = format!("services:\n  a:\n    volumes:\n      - {volume}\n");
    tree_bind(&load(&text).unwrap(), "a")
}

#[test]
fn a_relative_bind_mount_is_a_bind_mount_of_the_job_tree() {
    for source in [".", "./src", "..", "../x"] {
        let rejected = bind(&format!("\"{source}:/work\""));
        // `..` from a file at the tree root leaves the tree.
        let inside = !source.starts_with("..");
        assert_eq!(rejected.is_some(), inside, "{source}");
    }
    let (service, source) = bind("./src:/work/src:ro").unwrap();
    assert_eq!(service, "a");
    assert_eq!(source, Path::new("/work/src"));
}

#[test]
fn a_relative_source_is_read_from_the_directory_of_the_file_that_names_it() {
    let read = reader(&[(
        "docker.compose/ci.yml",
        "services:\n  a:\n    volumes: [\"..:/work\", \"../..:/up\"]\n",
    )]);
    let compose =
        Compose::load(Path::new(ROOT), Path::new("docker.compose/ci.yml"), &read).unwrap();
    let (_, source) = tree_bind(&compose, "a").unwrap();
    assert_eq!(source, Path::new("/work"));
}

#[test]
fn an_absolute_source_under_the_job_tree_is_rejected_and_elsewhere_is_not() {
    assert_eq!(bind("/work/data:/data").unwrap().1, Path::new("/work/data"));
    assert!(bind("/work:/data").is_some());
    assert_eq!(bind("/var/run/docker.sock:/var/run/docker.sock"), None);
    assert_eq!(bind("/workshop:/data"), None);
}

#[test]
fn named_and_anonymous_volumes_are_not_bind_mounts() {
    assert_eq!(bind("cargo-registry:/usr/local/cargo/registry"), None);
    assert_eq!(bind("/var/lib/postgresql"), None);
}

fn unresolved(volume: &str) -> Option<(String, MountProblem)> {
    let text = format!("services:\n  a:\n    volumes:\n      - {volume}\n");
    problem(&load(&text).unwrap(), "a")
}

#[test]
fn a_source_that_has_to_be_interpolated_or_expanded_is_refused() {
    // With TREE unset the first mounts the compose directory, which is in the job tree.
    for source in ["${TREE:-.}", "$TREE", "./${X}", "${VOLUME}", "~/.cache"] {
        assert_eq!(
            unresolved(&format!("\"{source}:/cache\"")),
            Some(("a".to_owned(), MountProblem::Unresolved(source.to_owned()))),
            "{source}"
        );
    }
}

#[test]
fn a_bind_source_in_the_long_form_that_has_to_be_resolved_is_refused_too() {
    for source in ["${TREE:-.}", "$HOME/x", "~/x"] {
        let text = format!("services:\n  a:\n    volumes:\n      - {{ type: bind, source: \"{source}\", target: /t }}\n");
        assert_eq!(
            problem(&load(&text).unwrap(), "a"),
            Some(("a".to_owned(), MountProblem::Unresolved(source.to_owned()))),
            "{source}"
        );
    }
    // A volume the file says is a volume is a name, whatever its text.
    let volume =
        "services:\n  a:\n    volumes:\n      - { type: volume, source: \"${V}\", target: /t }\n";
    assert_eq!(problem(&load(volume).unwrap(), "a"), None);
}

#[test]
fn a_bind_mount_in_the_long_form_is_found_too() {
    let long = "services:\n  a:\n    volumes:\n      - type: bind\n        source: ./src\n        target: /src\n      - type: volume\n        source: ./not-a-bind\n        target: /v\n";
    let compose = load(long).unwrap();
    assert_eq!(tree_bind(&compose, "a").unwrap().1, Path::new("/work/src"));
    let named = "services:\n  a:\n    volumes:\n      - type: volume\n        source: data\n        target: /v\n      - type: tmpfs\n        target: /t\n      - type: bind\n        source: /run/x\n        target: /x\n      - type: bind\n        source: \"${X}/y\"\n        target: /y\n";
    // The last one is a bind whose source has to be interpolated; the rest are no host path of the tree.
    assert_eq!(
        problem(&load(named).unwrap(), "a"),
        Some((
            "a".to_owned(),
            MountProblem::Unresolved("${X}/y".to_owned())
        ))
    );
}

#[test]
fn only_the_services_a_job_starts_are_checked() {
    let compose = load("services:\n  a: {}\n  b:\n    volumes: [\".:/work\"]\n").unwrap();
    assert_eq!(tree_bind(&compose, "a"), None);
    assert_eq!(tree_bind(&compose, "b").unwrap().0, "b");
}

#[test]
fn a_service_that_extends_another_has_its_mounts_and_dependencies() {
    let compose = load(
        "services:\n  base:\n    volumes: [\".:/work\"]\n    depends_on: [db]\n  db: {}\n  child:\n    extends: base\n  other:\n    extends: { service: base }\n",
    )
    .unwrap();
    assert_eq!(tree_bind(&compose, "child").unwrap().0, "child");
    assert_eq!(tree_bind(&compose, "other").unwrap().0, "other");
    assert_eq!(
        names(&compose.started_by("child").unwrap()),
        ["child", "db"]
    );
}

#[test]
fn a_service_that_extends_a_file_has_its_mounts_from_that_file() {
    let read = reader(&[
        (
            "c.yml",
            "services:\n  a:\n    extends: { file: sub/base.yml, service: base }\n",
        ),
        (
            "sub/base.yml",
            "services:\n  base:\n    volumes: [\"../src:/src\"]\n",
        ),
    ]);
    let compose = Compose::load(Path::new(ROOT), Path::new("c.yml"), &read).unwrap();
    // `../src` is read from `sub/`, the directory of the file that names it.
    assert_eq!(tree_bind(&compose, "a").unwrap().1, Path::new("/work/src"));
}

#[test]
fn a_service_that_extends_itself_is_an_error() {
    let err = load("services:\n  a:\n    extends: a\n").unwrap_err();
    assert!(matches!(err, ComposeError::ExtendsLoop { .. }), "{err}");
    let err = load("services:\n  a:\n    extends: b\n  b:\n    extends: a\n").unwrap_err();
    assert_eq!(
        err.to_string(),
        "`extends` goes in a circle through service `a`"
    );
}

#[test]
fn extending_a_service_that_is_not_there_is_an_error() {
    let err = load("services:\n  a:\n    extends: ghost\n").unwrap_err();
    assert!(matches!(err, ComposeError::NoService { service, .. } if service == "ghost"));
}

#[test]
fn a_file_that_cannot_be_read_or_parsed_is_an_error() {
    let read = reader(&[(
        "c.yml",
        "services:\n  a:\n    extends: { file: gone.yml, service: x }\n",
    )]);
    let err = Compose::load(Path::new(ROOT), Path::new("c.yml"), &read).unwrap_err();
    assert!(matches!(err, ComposeError::Read { .. }), "{err}");
    assert!(
        err.to_string().starts_with("cannot read /work/gone.yml:"),
        "{err}"
    );

    let err = load("services: [unclosed").unwrap_err();
    assert!(matches!(err, ComposeError::Yaml { .. }), "{err}");
    assert!(
        err.to_string().starts_with("/work/c.yml is not YAML:"),
        "{err}"
    );
}

#[test]
fn a_file_that_is_not_shaped_like_a_compose_file_is_an_error() {
    for text in [
        "just a string",
        "services: 3",
        "services:\n  a: 3\n",
        "services:\n  a:\n    depends_on: 3\n",
        "services:\n  a:\n    depends_on: [1]\n",
        "services:\n  a:\n    volumes: 3\n",
        "services:\n  a:\n    volumes: [3]\n",
        "services:\n  a:\n    volumes: [{ type: bind }]\n",
        "services:\n  a:\n    extends: 3\n",
        "services:\n  a:\n    extends: { file: x.yml }\n",
        "services: { a: {} }\nvolumes: 3\n",
        "services: { a: {} }\nnetworks: [1]\n",
    ] {
        let err = load(text).unwrap_err();
        assert!(matches!(err, ComposeError::Shape { .. }), "{text}: {err}");
        assert!(err.to_string().starts_with("/work/c.yml: "), "{err}");
    }
}

#[test]
fn a_file_with_no_services_or_empty_sections_is_fine() {
    assert_eq!(load("services:\n").unwrap().services().count(), 0);
    assert_eq!(load("{}").unwrap().services().count(), 0);
    let compose = load("services:\n  a:\n    depends_on:\n    volumes:\n    extends:\n").unwrap();
    assert_eq!(names(&compose.started_by("a").unwrap()), ["a"]);
}

// r[verify jobs.service-set]
#[test]
fn a_service_starts_what_it_links_or_takes_volumes_or_a_namespace_from() {
    for setting in [
        "links: [db]",
        "links: [\"db:database\"]",
        "volumes_from: [db]",
        "volumes_from: [\"db:ro\"]",
        "network_mode: \"service:db\"",
        "ipc: \"service:db\"",
        "pid: \"service:db\"",
    ] {
        let text = format!("services:\n  job:\n    image: busybox\n    {setting}\n  db:\n    image: busybox\n  other: {{}}\n");
        let compose = load(&text).unwrap();
        assert_eq!(
            names(&compose.started_by("job").unwrap()),
            ["db", "job"],
            "{setting}"
        );
    }
}

#[test]
fn what_is_not_a_service_is_not_started() {
    let text = "services:\n  job:\n    volumes_from: [\"container:other\"]\n    network_mode: host\n    ipc: shareable\n  other: {}\n";
    let compose = load(text).unwrap();
    assert_eq!(names(&compose.started_by("job").unwrap()), ["job"]);
}

#[test]
fn what_an_implicit_dependency_mounts_is_checked() {
    let text =
        "services:\n  job:\n    network_mode: \"service:db\"\n  db:\n    volumes: [\".:/work\"]\n";
    assert_eq!(tree_bind(&load(text).unwrap(), "job").unwrap().0, "db");
}

#[test]
fn links_and_volumes_from_of_an_extended_service_are_inherited_and_a_joined_service_replaced() {
    let text = "services:\n  base:\n    links: [a]\n    network_mode: \"service:b\"\n  child:\n    extends: base\n    volumes_from: [c]\n  host:\n    extends: base\n    network_mode: host\n  a: {}\n  b: {}\n  c: {}\n";
    let compose = load(text).unwrap();
    assert_eq!(
        names(&compose.started_by("child").unwrap()),
        ["a", "b", "c", "child"]
    );
    // The extending service's own `network_mode` replaces the one it extends.
    assert_eq!(names(&compose.started_by("host").unwrap()), ["a", "host"]);
}

#[test]
fn a_service_with_a_setting_of_the_wrong_shape_is_an_error() {
    for text in [
        "services:\n  a:\n    links: 3\n",
        "services:\n  a:\n    links: [3]\n",
        "services:\n  a:\n    volumes_from: [{}]\n",
        "services:\n  a:\n    network_mode: 3\n",
        "services:\n  a:\n    volumes: [{ type: volume }]\n",
    ] {
        let err = load(text).unwrap_err();
        assert!(matches!(err, ComposeError::Shape { .. }), "{text}: {err}");
    }
}

#[test]
fn a_mount_of_an_extending_service_replaces_the_extended_one_at_the_same_target() {
    let text = "services:\n  base:\n    volumes: [\"./src:/data\", \"./keep:/keep\"]\n  job:\n    extends: base\n    volumes: [\"cache:/data\"]\n  plain:\n    extends: base\n";
    let compose = load(text).unwrap();
    // `/data` is a named volume in `job`; the bind of `/keep` stays.
    assert_eq!(
        tree_bind(&compose, "job").unwrap().1,
        Path::new("/work/keep")
    );
    let only = "services:\n  base:\n    volumes: [\"./src:/data\"]\n  job:\n    extends: base\n    volumes: [\"cache:/data\"]\n";
    assert_eq!(problem(&load(only).unwrap(), "job"), None);
    // Without the replacement the inherited bind is the child's.
    assert_eq!(
        tree_bind(&compose, "plain").unwrap().1,
        Path::new("/work/src")
    );
    let plain = "services:\n  base:\n    volumes: [\"./src:/data\"]\n  plain:\n    extends: base\n";
    assert_eq!(
        tree_bind(&load(plain).unwrap(), "plain").unwrap().1,
        Path::new("/work/src")
    );
}

#[test]
fn a_mount_that_replaces_another_with_a_different_form_still_replaces_it() {
    let text = "services:\n  base:\n    volumes: [\"./src:/data\"]\n  job:\n    extends: base\n    volumes:\n      - { type: tmpfs, target: /data }\n";
    assert_eq!(problem(&load(text).unwrap(), "job"), None);
}

#[test]
fn the_volumes_with_no_name_are_found_in_the_services_that_start() {
    let compose = demo();
    let started = compose.started_by("job-dtest").unwrap();
    let anonymous = compose.anonymous_mounts(&started);
    assert_eq!(anonymous.len(), 1);
    assert_eq!(anonymous[0].service, "db");
    assert_eq!(
        anonymous[0]
            .mount
            .get("target")
            .and_then(|target| target.as_str()),
        Some("/var/lib/postgresql")
    );
    // `job` alone starts no database.
    assert_eq!(
        compose.anonymous_mounts(&compose.started_by("job").unwrap()),
        []
    );
}

#[test]
fn a_volume_of_the_long_form_with_no_source_has_no_name_either() {
    let text = "services:\n  a:\n    volumes:\n      - { type: volume, target: /d, read_only: true }\n      - { type: volume, source: \"\", target: /e }\n      - { type: volume, source: named, target: /f }\n";
    let compose = load(text).unwrap();
    let anonymous = compose.anonymous_mounts(&compose.started_by("a").unwrap());
    let targets: Vec<_> = anonymous
        .iter()
        .filter_map(|mount| mount.mount.get("target").and_then(|target| target.as_str()))
        .collect();
    assert_eq!(targets, ["/d", "/e"]);
}

#[test]
fn the_default_network_is_labelled_unless_the_file_declares_it() {
    let labelled = |text: &str| -> Vec<String> {
        load(text)
            .unwrap()
            .labelled_networks()
            .into_iter()
            .map(str::to_owned)
            .collect()
    };
    assert_eq!(labelled("services: { a: {} }\n"), ["default"]);
    assert_eq!(
        labelled("services: { a: {} }\nnetworks:\n  back:\n  shared: { external: true }\n"),
        ["back", "default"]
    );
    assert_eq!(
        labelled("services: { a: {} }\nnetworks:\n  default: {}\n"),
        ["default"]
    );
    assert_eq!(
        labelled("services: { a: {} }\nnetworks:\n  default: { external: true, name: shared }\n"),
        [] as [String; 0]
    );
}

#[test]
fn a_service_called_container_is_a_service_like_any_other() {
    for setting in [
        "links: [container]",
        "links: [\"container:alias\"]",
        "volumes_from: [container]",
        "volumes_from: [\"container:ro\"]",
    ] {
        let text =
            format!("services:\n  job:\n    {setting}\n  container:\n    volumes: [\".:/data\"]\n");
        let compose = load(&text).unwrap();
        // `volumes_from: ["container:ro"]` is the external container `ro`; the others name the service.
        if setting.contains("container:ro") && setting.starts_with("volumes_from") {
            assert_eq!(
                names(&compose.started_by("job").unwrap()),
                ["job"],
                "{setting}"
            );
        } else {
            assert_eq!(
                names(&compose.started_by("job").unwrap()),
                ["container", "job"],
                "{setting}"
            );
            assert_eq!(
                tree_bind(&compose, "job").unwrap().0,
                "container",
                "{setting}"
            );
        }
    }
}

#[test]
fn the_file_says_which_volumes_it_declares() {
    let compose =
        load("services: { a: {} }\nvolumes:\n  mine:\n  theirs: { external: true }\n").unwrap();
    assert!(compose.declares_volume("mine"));
    assert!(compose.declares_volume("theirs"));
    assert!(!compose.declares_volume("other"));
}
