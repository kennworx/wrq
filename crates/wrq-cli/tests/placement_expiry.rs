//! The placement expiry enforcer operates on the local engine without the pool runner.

use std::{
    ffi::OsString,
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::{Child, Command, Output},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

struct ExpiryDockerStub {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl ExpiryDockerStub {
    fn new() -> Self {
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join("containers")).unwrap();
        let script = format!(
            r#"#!/bin/sh
ROOT='{0}'
case "$1 $2" in
  'info --format')
    printf '%s/engine-root\n' "$ROOT"
    exit 0;;
  'container ls'|'ps --all'|'ps -aq')
    # Filter by label=wrq.job=X and label=wrq.runner=Y
    job=''
    runner=''
    prev=''
    for a in "$@"; do
      if [ "$prev" = '--filter' ]; then
        case "$a" in
          label=wrq.job=*) job="${{a#label=wrq.job=}}";;
          label=wrq.runner=*) runner="${{a#label=wrq.runner=}}";;
        esac
      fi
      prev="$a"
    done
    for f in "$ROOT"/containers/*.meta; do
      [ -f "$f" ] || continue
      c_id=$(sed -n '1p' "$f")
      c_job=$(sed -n '2p' "$f")
      c_runner=$(sed -n '3p' "$f")
      [ -n "$job" ] && [ "$c_job" != "$job" ] && continue
      [ -n "$runner" ] && [ "$c_runner" != "$runner" ] && continue
      printf '%s\n' "$c_id"
    done
    exit 0;;
  'container inspect')
    id="$3"
    f="$ROOT/containers/$id.meta"
    if [ ! -f "$f" ]; then
      echo "Error: No such container: $id" >&2
      exit 1
    fi
    c_job=$(sed -n '2p' "$f")
    c_runner=$(sed -n '3p' "$f")
    printf '[{{"Id":"%s","Name":"/%s","State":{{"Status":"running","Running":true,"ExitCode":0,"OOMKilled":false,"Pid":1234}},"Config":{{"Labels":{{"wrq.job":"%s","wrq.host":"pool-host","wrq.runner":"%s"}}}}}}]\n' "$id" "$id" "$c_job" "$c_runner"
    exit 0;;
  'container rm')
    for a in "$@"; do
      case "$a" in container|rm|--force|-f|--volumes|-v) continue;; esac
      rm -f "$ROOT/containers/$a.meta"
    done
    exit 0;;
esac
exit 0
"#,
            root.display()
        );
        let docker = root.join("docker");
        fs::write(&docker, script).unwrap();
        fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();
        Self { _dir: dir, root }
    }

    fn bin(&self) -> &Path {
        &self.root
    }

    fn path(&self) -> OsString {
        let mut combined = OsString::from(self.root.as_os_str());
        if let Some(existing) = std::env::var_os("PATH") {
            combined.push(":");
            combined.push(existing);
        }
        combined
    }

    fn add_container(&self, name: &str, job: &str, runner: &str) {
        fs::write(
            self.root.join("containers").join(format!("{name}.meta")),
            format!("{name}\n{job}\n{runner}\n"),
        )
        .unwrap();
    }

    fn has_container(&self, name: &str) -> bool {
        self.root
            .join("containers")
            .join(format!("{name}.meta"))
            .exists()
    }

    fn engine_root(&self) -> String {
        format!("{}/engine-root", self.root.display())
    }
}

fn containers(fake: &ExpiryDockerStub, services: &[(&str, &str)]) {
    for (name, runner) in services {
        let job = if *name == "blocked" { "job-2" } else { "job-1" };
        fake.add_container(&format!("placement-{name}-1"), job, runner);
    }
}

fn write_lease(fake: &ExpiryDockerStub, dir: &Path, attempt: &str, deadline_ms: u64) -> PathBuf {
    wrq_runner::Runner::write_placement_lease_fixture(
        dir,
        attempt,
        "pool-host",
        "owner",
        &fake.engine_root(),
        deadline_ms,
    )
    .expect("write lease fixture")
}

fn enforcer(fake: &ExpiryDockerStub, dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_wrq"));
    command
        .env("PATH", fake.path())
        .env("WRQ_CONTAINER_SOCKET", "")
        .args(["placement-expiry", "--state-dir"])
        .arg(dir);
    command
}

fn sweep(fake: &ExpiryDockerStub, dir: &Path) -> Output {
    enforcer(fake, dir)
        .arg("--once")
        .output()
        .expect("run one expiry pass")
}

fn record(path: &Path) -> (bool, Option<u64>) {
    wrq_runner::snapshot_db::load(path, |db| {
        db.query_row(
            "SELECT sealed, verified_ms FROM placement_lease",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get::<_, Option<i64>>(1)?.map(i64::cast_unsigned),
                ))
            },
        )
    })
    .expect("read the lease record")
}

struct Enforcer(Child);

impl Enforcer {
    fn terminate(&mut self) {
        assert!(Command::new("kill")
            .args(["-TERM", &self.0.id().to_string()])
            .status()
            .expect("signal enforcer")
            .success());
        assert!(self.0.wait().expect("reap enforcer").success());
    }
}

impl Drop for Enforcer {
    fn drop(&mut self) {
        let _killed = self.0.kill();
        let _reaped = self.0.wait();
    }
}

fn checked_sweep(fake: &ExpiryDockerStub, dir: &Path) {
    let result = sweep(fake, dir);
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("local clock after the Unix epoch")
            .as_millis(),
    )
    .expect("Unix milliseconds fit in u64")
}

// r[verify cluster.placement-expiry]
// r[verify cluster.placement-stop-proof]
#[test]
fn placement_expiry_removes_all_owned_containers_without_a_runner_service() {
    let fake = ExpiryDockerStub::new();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    containers(
        &fake,
        &[
            ("main", "owner"),
            ("sidecar", "owner"),
            ("other-tenant", "other"),
            ("blocked", "owner"),
        ],
    );
    let main = "placement-main-1";
    let blocked = "placement-blocked-1";
    let docker = fake.bin().join("docker");
    let real = fake.bin().join("docker-fake");
    fs::rename(&docker, &real).unwrap();
    fs::write(
        &docker,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n  'container inspect {main}') sleep 2.2 ;;\n  'container rm --force {blocked}') sleep 3.8; exit 1 ;;\nesac\nexec '{}' \"$@\"\n",
            real.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();
    let deadline = now_ms() + 500;
    let blocked_lease = write_lease(&fake, dir.path(), "job-2", deadline - 350);
    let lease = write_lease(&fake, dir.path(), "job-1", deadline);
    let bad = dir.path().join("bad.sqlite");
    fs::write(&bad, "broken snapshot").unwrap();
    let mut service = Enforcer(enforcer(&fake, dir.path()).spawn().unwrap());
    let verified = loop {
        if let (true, Some(verified)) = record(&lease) {
            break verified;
        }
        assert_eq!(service.0.try_wait().unwrap(), None, "enforcer exited");
        assert!(now_ms() < deadline + 5_000, "no verified stop");
        wrq_runner::clock::sleep_blocking(Duration::from_millis(20));
    };
    assert!((deadline + 2_200..=deadline + 5_000).contains(&verified));
    assert!(now_ms() <= deadline + 5_000, "stop was observed late");
    assert!(fake.has_container("placement-blocked-1"));
    // The directory has leases but no runner-id. Stop work without offering new grants.
    assert!(!dir.path().join("settlement-ready").exists());
    fs::remove_file(bad).unwrap();
    fs::remove_file(blocked_lease).unwrap();
    service.terminate();
    assert!(!fake.has_container("placement-main-1"));
    assert!(!fake.has_container("placement-sidecar-1"));
    assert!(fake.has_container("placement-other-tenant-1"));
    checked_sweep(&fake, dir.path());
}

#[test]
fn placement_expiry_preserves_a_live_renewed_lease() {
    let fake = ExpiryDockerStub::new();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    containers(&fake, &[("main", "owner")]);
    let deadline = now_ms() + 150;
    write_lease(&fake, dir.path(), "job-1", deadline);
    write_lease(&fake, dir.path(), "job-1", deadline + 60_000);
    wrq_runner::clock::sleep_blocking(Duration::from_millis(150));
    checked_sweep(&fake, dir.path());
    assert!(fake.has_container("placement-main-1"));
}

// r[verify cluster.placement-stop-proof]
#[test]
fn placement_expiry_never_proves_a_stop_on_a_different_engine() {
    let fake = ExpiryDockerStub::new();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let lease = write_lease(&fake, dir.path(), "job-1", now_ms());
    let set_engine = |engine: &str| {
        rusqlite::Connection::open(&lease)
            .unwrap()
            .execute("UPDATE placement_lease SET engine=?1", [engine])
            .unwrap();
    };
    set_engine("/different/engine");
    let failure = sweep(&fake, dir.path());
    assert!(!failure.status.success());
    assert!(String::from_utf8_lossy(&failure.stderr).contains("placement lease engine mismatch"));
    assert_eq!(record(&lease), (true, None));
    set_engine(&fake.engine_root());
    checked_sweep(&fake, dir.path());
    assert!(matches!(record(&lease), (true, Some(_))));
}

// r[verify cluster.placement-stop-proof]
#[test]
fn placement_expiry_retries_a_sealed_lease_when_removal_did_not_stop_it() {
    let fake = ExpiryDockerStub::new();
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    containers(&fake, &[("main", "owner")]);
    let lease = write_lease(&fake, dir.path(), "job-1", now_ms());
    let docker = fake.bin().join("docker");
    let real = fake.bin().join("docker-fake");
    fs::rename(&docker, &real).unwrap();
    fs::write(
        &docker,
        format!(
            "#!/bin/sh\n[ \"$1 $2\" = 'container rm' ] && exit 0\nexec '{}' \"$@\"\n",
            real.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o755)).unwrap();
    let failure = sweep(&fake, dir.path());
    assert!(!failure.status.success());
    assert!(String::from_utf8_lossy(&failure.stderr).contains("containers still present"));
    assert_eq!(record(&lease), (true, None));
    assert!(fake.has_container("placement-main-1"));
    fs::rename(&real, &docker).unwrap();
    checked_sweep(&fake, dir.path());
    assert!(matches!(record(&lease), (true, Some(_))));
    assert!(!fake.has_container("placement-main-1"));
}
