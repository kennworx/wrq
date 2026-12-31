//! Script-level checks of how `just runner-up` (`just/scripts/runner.sh`) writes the host config's `[tla]`
//! engine identities from the repo pins (`just/scripts/engine-identity.sh`). A fake Docker client records
//! its calls and keeps the config the script loads into the volume; no Docker is needed. Each run
//! uses a copy of the scripts and pins in a temporary tree, since the scripts work from their own
//! checkout.
#![expect(
    clippy::unwrap_used,
    reason = "fixture failures identify their call site"
)]
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Output},
};
use tempfile::TempDir;

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// The files of the checkout that the scripts read.
const FILES: [&str; 6] = [
    "just/scripts/runner.sh",
    "just/scripts/wrq-context.sh",
    "just/scripts/engine-identity.sh",
    "examples/mgr-host/host.toml",
    "just/deps/tlx.rev",
    "docker.compose/jars.sha256",
];

/// A fake `docker`: every call is logged; the container never exists; the config load keeps its
/// standard input in `loaded.toml` and the unit write in `unit.container`; the storage root is the
/// Podman account's.
const FAKE_DOCKER: &str = r#"#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FAKE_DIR/log"
case "$*" in
    *' volume inspect '*) test -f "$FAKE_DIR/loaded.toml" ;;
    *' --entrypoint cat '*'/etc/wrq/host.toml'*) cat "$FAKE_DIR/loaded.toml" ;;
    *' inspect '*) exit 1 ;;
    *' info '*) echo /srv/podman/.local/share/containers/storage ;;
    *' run --rm -i '*':/units '*) cat > "$FAKE_DIR/unit.container" ;;
    *' run --rm -i '*) cat > "$FAKE_DIR/loaded.toml" ;;
esac
"#;

/// A fake `docker` for `down`: every call is logged, and an inspect of the runner's container shows
/// the `wrq.runner` label `FAKE_LABEL` (empty for none) and the id `fake-runner-id`.
/// The `PODMAN_SYSTEMD_UNIT` label `FAKE_UNIT` (empty for none) comes last.
const FAKE_DOCKER_DOWN: &str = r#"#!/usr/bin/env bash
printf '%s\n' "$*" >> "$FAKE_DIR/log"
case "$*" in
    *' inspect '*) printf '%s fake-runner-id %s\n' "$FAKE_LABEL" "$FAKE_UNIT" ;;
esac
"#;

/// An `awk` that refuses a newline in a `-v` value, as the Mac's does (`awk: newline in string`),
/// then runs the system one: a multi-line text must reach awk some other way.
const STRICT_AWK: &str = r#"#!/usr/bin/env bash
prev=
for arg in "$@"; do
    if [ "$prev" = -v ] && [[ $arg == *$'\n'* ]]; then
        echo "awk: newline in string $arg" >&2; exit 2
    fi
    prev=$arg
done
exec /usr/bin/awk "$@"
"#;

/// A copy of the checkout's scripts and pins, and a fake Docker on the path.
struct Tree {
    dir: TempDir,
}

impl Tree {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        for file in FILES {
            let to = dir.path().join(file);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::copy(Path::new(ROOT).join(file), to).unwrap();
        }
        let bin = dir.path().join("bin");
        fs::create_dir(&bin).unwrap();
        for (name, script) in [("docker", FAKE_DOCKER), ("awk", STRICT_AWK)] {
            fs::write(bin.join(name), script).unwrap();
            fs::set_permissions(bin.join(name), fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self { dir }
    }

    fn path(&self, file: &str) -> PathBuf {
        self.dir.path().join(file)
    }

    /// `just/scripts/runner.sh up` over the tree, with `config` as the host config when given.
    fn up(&self, config: Option<&Path>) -> Output {
        self.up_run(config, &[])
    }

    /// `up` with extra environment variables.
    fn up_with(&self, env: &[(&str, &str)]) -> Output {
        self.up_run(None, env)
    }

    fn up_run(&self, config: Option<&Path>, env: &[(&str, &str)]) -> Output {
        let mut command = Command::new("bash");
        command.envs(env.iter().copied());
        command
            .arg(self.path("just/scripts/runner.sh"))
            .arg("up")
            .env("FAKE_DIR", self.dir.path())
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.path("bin").display(),
                    std::env::var("PATH").unwrap()
                ),
            )
            .env_remove("WRQ_RUNNER_CONFIG");
        if let Some(config) = config {
            command.env("WRQ_RUNNER_CONFIG", config);
        }
        command.output().unwrap()
    }

    /// `just/scripts/runner.sh down` over the tree, for a container whose `wrq.runner` label is `label`.
    fn down(&self, label: &str) -> Output {
        self.down_unit(label, "")
    }

    /// `down` for a container that also carries the `PODMAN_SYSTEMD_UNIT` label `unit`.
    fn down_unit(&self, label: &str, unit: &str) -> Output {
        let bin = self.path("bin/docker");
        fs::write(&bin, FAKE_DOCKER_DOWN).unwrap();
        Command::new("bash")
            .arg(self.path("just/scripts/runner.sh"))
            .arg("down")
            .env("FAKE_DIR", self.dir.path())
            .env("FAKE_LABEL", label)
            .env("FAKE_UNIT", unit)
            .env("WRQ_RUNNER_CONTAINER", "wrq-runner-mine")
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.path("bin").display(),
                    std::env::var("PATH").unwrap()
                ),
            )
            .output()
            .unwrap()
    }

    /// The Docker calls so far, one per line (empty when there were none).
    fn calls(&self) -> String {
        fs::read_to_string(self.path("log")).unwrap_or_default()
    }

    /// The Quadlet unit the script wrote.
    fn unit(&self) -> String {
        fs::read_to_string(self.path("unit.container")).unwrap()
    }

    /// The config the script loaded into the volume.
    fn loaded(&self) -> String {
        fs::read_to_string(self.path("loaded.toml")).unwrap()
    }
}

fn pin(tree: &Tree, file: &str) -> String {
    fs::read_to_string(tree.path(file))
        .unwrap()
        .trim()
        .to_owned()
}

fn text(out: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The value of `key = "..."` in a TOML text.
fn value(toml: &str, key: &str) -> String {
    let prefix = format!("{key} = \"");
    toml.lines()
        .find_map(|line| line.strip_prefix(&prefix)?.strip_suffix('"'))
        .unwrap()
        .to_owned()
}

#[test]
fn runner_up_refuses_to_remove_an_existing_scratch_mount() {
    for replacement in ["", "[storage]\nscratch_dir = '/srv/new'\n"] {
        let tree = Tree::new();
        let config = tree.path("scratch.toml");
        fs::write(&config, "[storage]\nscratch_dir = '/srv/old'\n").unwrap();
        assert!(tree.up(Some(&config)).status.success());
        let original_unit = tree.unit();
        let original_config = tree.loaded();
        fs::write(&config, replacement).unwrap();
        let out = tree.up(Some(&config));
        assert!(!out.status.success(), "{}", text(&out));
        assert!(text(&out).contains("scratch_dir"), "{}", text(&out));
        assert_eq!(tree.unit(), original_unit);
        assert_eq!(tree.loaded(), original_config);
    }
}

#[test]
fn runner_up_writes_the_tla_identities_from_the_pins() {
    let tree = Tree::new();
    let out = tree.up(None);
    assert!(out.status.success(), "{}", text(&out));

    let loaded = tree.loaded();
    let rev = pin(&tree, "just/deps/tlx.rev");
    assert_eq!(value(&loaded, "tlx_rev"), rev);
    let jar_version = value(&loaded, "jar_version");
    assert_eq!(jar_version.len(), 64, "{loaded}");
    // The example's own settings are still there, once, and the table is valid TOML.
    assert_eq!(
        loaded.lines().filter(|l| *l == "[tla]").count(),
        1,
        "{loaded}"
    );
    assert!(loaded.contains("[cpus]"), "{loaded}");
    wrq_core::HostConfig::parse(&loaded).unwrap();
    // The values are printed for the operator.
    let printed = text(&out);
    assert!(printed.contains(&rev), "{printed}");
    assert!(printed.contains(&jar_version), "{printed}");
    // The checked-in example carries no value that goes stale.
    let example = fs::read_to_string(Path::new(ROOT).join("examples/mgr-host/host.toml")).unwrap();
    assert!(!example.contains("tlx_rev ="), "{example}");
    assert!(!example.contains("jar_version ="), "{example}");

    // The identities follow the pins: no copy of the old values is kept.
    fs::write(tree.path("just/deps/tlx.rev"), "0123456789abcdef\n").unwrap();
    let moved = Tree::up(&tree, None);
    assert!(moved.status.success(), "{}", text(&moved));
    assert_eq!(value(&tree.loaded(), "tlx_rev"), "0123456789abcdef");
}

#[test]
fn runner_up_puts_the_identities_in_the_config_tla_table() {
    let tree = Tree::new();
    let config = tree.path("mine.toml");
    fs::write(
        &config,
        "[cpus]\ntla=[0]\ngeneral=[]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[tla]\nhistory_factor = 2\n",
    )
    .unwrap();
    let out = tree.up(Some(&config));
    assert!(out.status.success(), "{}", text(&out));
    let loaded = tree.loaded();
    assert_eq!(
        loaded.lines().filter(|l| *l == "[tla]").count(),
        1,
        "{loaded}"
    );
    assert!(loaded.contains("history_factor = 2"), "{loaded}");
    let parsed = wrq_core::HostConfig::parse(&loaded).unwrap();
    assert_eq!(
        parsed.tla.tlx_rev.as_deref(),
        Some(&*pin(&tree, "just/deps/tlx.rev"))
    );
    assert!(parsed.tla.jar_version.is_some());
}

#[test]
fn runner_up_refuses_a_config_with_its_own_identities() {
    let tree = Tree::new();
    let config = tree.path("stale.toml");
    fs::write(
        &config,
        "[cpus]\ntla=[0]\ngeneral=[]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n[tla]\ntlx_rev = \"old\"\n",
    )
    .unwrap();
    let out = tree.up(Some(&config));
    assert!(!out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("tlx_rev"), "{}", text(&out));
    assert_eq!(tree.calls(), "");
}

#[test]
fn runner_up_refuses_when_a_pin_file_is_missing() {
    for missing in ["just/deps/tlx.rev", "docker.compose/jars.sha256"] {
        let tree = Tree::new();
        fs::remove_file(tree.path(missing)).unwrap();
        let out = tree.up(None);
        assert!(!out.status.success(), "{missing}: {}", text(&out));
        let said = text(&out);
        assert!(
            said.contains(&format!("pin file missing: {missing}")),
            "{said}"
        );
        // Nothing on the Docker host was touched: no volume, no config, no container.
        assert_eq!(tree.calls(), "", "{missing}");
    }
}

#[test]
fn the_computed_jar_version_matches_tla_md() {
    let out = Command::new("bash")
        .arg(Path::new(ROOT).join("just/scripts/engine-identity.sh"))
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let computed = String::from_utf8(out.stdout).unwrap();
    let stated = fs::read_to_string(Path::new(ROOT).join("docker.compose/TLA.md")).unwrap();
    assert_eq!(
        value(&computed, "jar_version"),
        value(&stated, "jar_version")
    );
    assert_eq!(value(&computed, "tlx_rev"), value(&stated, "tlx_rev"));
    assert_eq!(
        value(&computed, "tlx_rev"),
        fs::read_to_string(Path::new(ROOT).join("just/deps/tlx.rev"))
            .unwrap()
            .trim()
    );
}

#[test]
fn runner_down_removes_only_its_own_container_and_volumes() {
    // The runner's container carries its own name as `wrq.runner`: it is stopped and removed by the
    // id the inspect showed, and no volume, network or image is touched (its state and config
    // volumes stay, as the glossary says they persist).
    let tree = Tree::new();
    let out = tree.down("wrq-runner-mine");
    assert!(out.status.success(), "{}", text(&out));
    let calls = tree.calls();
    let calls: Vec<&str> = calls.lines().collect();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(calls[0].contains("container inspect"), "{calls:?}");
    assert!(
        calls[1].ends_with("stop --time -1 fake-runner-id"),
        "{calls:?}"
    );
    assert!(calls[2].ends_with("rm fake-runner-id"), "{calls:?}");
    // A container of that name without the label, or with another runner's, is refused untouched.
    for label in ["", "wrq-runner-theirs"] {
        let tree = Tree::new();
        let out = tree.down(label);
        assert!(!out.status.success(), "label {label:?}: {}", text(&out));
        let calls = tree.calls();
        assert_eq!(calls.lines().count(), 1, "label {label:?}: {calls}");
        assert!(calls.contains("inspect"), "{calls}");
    }
}

#[test]
fn runner_up_writes_a_quadlet_unit_that_restarts_with_the_host() {
    let tree = Tree::new();
    let out = tree.up(None);
    assert!(out.status.success(), "{}", text(&out));
    let unit = tree.unit();
    // systemd starts it at boot and again after a stop it did not ask for.
    for want in [
        "ContainerName=wrq-runner",
        "Image=localhost/wrq-runner:latest",
        "Requires=podman.socket",
        "StartLimitIntervalSec=0",
        "Restart=always",
        "RestartSec=5",
        "WantedBy=default.target",
        "StopTimeout=300",
        "Volume=wrq-state:/var/lib/wrq",
        "Volume=wrq-config:/etc/wrq:ro",
        "Volume=/sys/fs/cgroup:/host-cgroup:ro",
        "Environment=WRQ_CGROUP_ROOT=/host-cgroup",
        "Volume=/run/user/1000/podman/podman.sock:/var/run/docker.sock",
        "Environment=WRQ_ROOT=/var/lib/wrq",
        "Label=\"wrq.runner=wrq-runner\"",
        "Label=\"org.opencontainers.image.title=wrq runner\"",
        "Exec=serve --config /etc/wrq/host.toml --host job-host",
    ] {
        assert!(
            unit.lines().any(|line| line == want),
            "lacks {want}:\n{unit}"
        );
    }
    // No docker run starts it: only the unit does, and the operator is told how.
    assert!(!tree.calls().contains(" run -d "), "{}", tree.calls());
    assert!(tree
        .calls()
        .contains("-v /srv/podman/.config/containers/systemd:/units"));
    let said = text(&out);
    assert!(
        said.contains("/srv/podman/.config/containers/systemd/wrq-runner.container"),
        "{said}"
    );
    for instruction in [
        "systemctl --user daemon-reload",
        "for an existing unit, run WRQ_RUNNER_CONTAINER=wrq-runner just runner-restart",
        "on first install, run systemctl --user start wrq-runner.service",
    ] {
        assert!(said.contains(instruction), "lacks {instruction}: {said}");
    }
    // Without a host name the page is not published.
    assert!(
        !unit.contains("traefik") && !unit.contains("Network="),
        "{unit}"
    );
    // No secret is mounted unless the operator names one.
    assert!(!unit.contains("Secret="), "{unit}");
}

#[test]
fn runner_up_mounts_the_named_podman_secrets_privately() {
    let tree = Tree::new();
    let out = tree.up_with(&[(
        "WRQ_RUNNER_SECRETS",
        "wrq-forgejo-token wrq-forgejo-registration",
    )]);
    assert!(out.status.success(), "{}", text(&out));
    let unit = tree.unit();
    for name in ["wrq-forgejo-token", "wrq-forgejo-registration"] {
        let want = format!("Secret={name},type=mount,mode=0600");
        assert!(
            unit.lines().any(|line| line == want),
            "lacks {want}:\n{unit}"
        );
    }
    // The lines belong to the container's section, before the service's.
    assert!(unit.find("Secret=").unwrap() < unit.find("[Service]").unwrap());
}

#[test]
fn runner_up_refuses_a_secret_name_that_is_not_one_before_touching_docker() {
    let tree = Tree::new();
    let out = tree.up_with(&[("WRQ_RUNNER_SECRETS", "ok-name bad,name")]);
    assert!(!out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("bad,name"), "{}", text(&out));
    assert_eq!(tree.calls(), "");
}

#[test]
fn runner_up_unit_publishes_the_page_when_a_host_name_is_set() {
    let tree = Tree::new();
    let out = tree.up_with(&[
        ("WRQ_RUNNER_HOST_NAME", "wrq.test.local"),
        ("WRQ_RUNNER_NETWORK", "other"),
    ]);
    assert!(out.status.success(), "{}", text(&out));
    let unit = tree.unit();
    for want in [
        "Network=other",
        // Ordered after the network's own unit, so a cold boot has the network first.
        "Wants=other-network.service",
        "After=other-network.service",
        "Label=\"traefik.docker.network=other\"",
        "Label=\"traefik.http.routers.wrq.rule=Host(`wrq.test.local`)\"",
        "Label=\"traefik.http.routers.wrq-http.middlewares=to-https@file\"",
    ] {
        assert!(
            unit.lines().any(|line| line == want),
            "lacks {want}:\n{unit}"
        );
    }
}

#[test]
fn runner_down_leaves_a_unit_managed_runner_to_systemd() {
    // `Restart=always` would start a container stopped by hand again, so down stops nothing.
    let tree = Tree::new();
    let out = tree.down_unit("wrq-runner-mine", "wrq-runner-mine.service");
    assert!(!out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("systemctl --user stop wrq-runner-mine.service"),
        "{}",
        text(&out)
    );
    assert!(!tree.calls().contains("stop --time"), "{}", tree.calls());
}

#[test]
fn runner_up_does_not_expand_a_glob_in_the_secret_names() {
    // The script runs in a directory with files; a `*` must be refused as a name, not become them.
    let tree = Tree::new();
    let out = tree.up_with(&[("WRQ_RUNNER_SECRETS", "*")]);
    assert!(!out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("not a Podman secret name: *"),
        "{}",
        text(&out)
    );
    assert_eq!(tree.calls(), "");
}
