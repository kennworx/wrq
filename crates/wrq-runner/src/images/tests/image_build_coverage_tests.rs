#![allow(clippy::unwrap_used, reason = "test fixture failures should panic")]

use super::*;
use crate::{MockEngine, MockEngineGuard};
use crate::{Runner, RunnerConfig};
use rusqlite::Connection;
use std::os::unix::net::UnixListener;
use tempfile::TempDir;

const JOURNAL: &str = "image-use-coverage.sqlite";
const IID: &str = "printf 'sha256:%064d' 1 > \"$iid\"; exit 0";

struct Fixture {
    root: TempDir,
    tree: TempDir,
    fake: MockEngineGuard,
    inputs: BuildInputs,
}

impl Fixture {
    fn new(finish: &str) -> Self {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let tree = tempfile::tempdir_in("../../tmp").unwrap();
        fs::write(tree.path().join("Dockerfile"), "FROM scratch\n").unwrap();
        let fake = MockEngine::install();
        let entered = root.path().join("entered");
        let release = root.path().join("release");
        let finish = finish.to_owned();
        fake.on_build(move |_engine, args| {
            let iid = args
                .windows(2)
                .find(|w| w[0] == "--iidfile")
                .map(|w| w[1].clone())
                .unwrap_or_default();
            let _ = fs::write(&entered, "");
            for _ in 0..200 {
                if release.exists() {
                    let output = Command::new("sh")
                        .args(["-c", &finish])
                        .env("iid", &iid)
                        .output();
                    return Some(output);
                }
                crate::clock::sleep_blocking(Duration::from_millis(10));
            }
            Some(Command::new("sh").args(["-c", "exit 2"]).output())
        });
        let inputs = BuildInputs {
            key: "a".repeat(64),
            base: Some(("fixture".into(), "version".into())),
            alias_project: None,
            tree: tree.path().into(),
            context: PathBuf::new(),
            dockerfile: "Dockerfile".into(),
            options: Vec::new(),
            uses: BuildUses::default(),
        };
        Self {
            root,
            tree,
            fake,
            inputs,
        }
    }

    fn runner(&self) -> Runner {
        Runner::open_combined(self.root.path(), RunnerConfig::default()).unwrap()
    }

    fn contained(&self) -> (Runner, UnixListener) {
        let socket = self.root.path().join("helper.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut runner = self.runner();
        runner.builds.build_helper = Some(socket);
        (runner, listener)
    }

    fn request(&self, runner: &Runner, job: &str) -> Build {
        let mut joined = None;
        runner
            .builds
            .prepare_base_observed(job, "job", &self.inputs, &BuildQuota::default(), |build| {
                joined = Some(build);
            })
            .unwrap();
        joined.unwrap()
    }

    fn entered(&self) -> bool {
        self.root.path().join("entered").exists()
    }

    fn release(&self) {
        fs::write(self.root.path().join("release"), "").unwrap();
    }

    fn db(&self) -> Connection {
        Connection::open(self.root.path().join(JOURNAL)).unwrap()
    }

    fn pending(&self) -> Vec<i64> {
        self.db()
            .prepare("SELECT scope FROM pending ORDER BY scope")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(|row| row.unwrap())
            .collect()
    }

    fn fill_journal(&self) {
        self.db()
            .execute_batch(
                "WITH RECURSIVE ids(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM ids WHERE n<1024)
             INSERT INTO pending(started_ms) SELECT 1 FROM ids;",
            )
            .unwrap();
    }
}

fn wait_for(mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "fixture did not advance"
        );
        crate::clock::sleep_blocking(Duration::from_millis(5));
    }
}

fn exchange_http(
    listener: &UnixListener,
    reply: impl FnOnce(&str, &str) -> (&'static str, String),
) -> (String, String) {
    let mut stream = None;
    wait_for(|| {
        stream = listener.accept().ok().map(|(stream, _)| stream);
        stream.is_some()
    });
    let mut stream = stream.unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(1)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut len = 0_usize;
    loop {
        let mut hdr = String::new();
        reader.read_line(&mut hdr).unwrap();
        if hdr == "\r\n" || hdr.is_empty() {
            break;
        }
        if let Some((n, v)) = hdr.split_once(':') {
            if n.eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut req_body = vec![0_u8; len];
    if len > 0 {
        std::io::Read::read_exact(&mut reader, &mut req_body).unwrap();
    }
    let body_str = String::from_utf8_lossy(&req_body).into_owned();
    let (status, resp_body) = reply(line.trim_end(), &body_str);
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
        resp_body.len()
    );
    stream.write_all(resp.as_bytes()).unwrap();
    (line, body_str)
}

fn cutoff(runner: &Runner) -> Option<i64> {
    let Some(journal) = runner.image_use_coverage() else {
        panic!("combined fixture has no journal");
    };
    journal.unknown_through_ms().unwrap()
}

fn outcome(build: &Build) -> std::result::Result<(), BuildFailure> {
    wait_for(|| build.result().is_some());
    build.result().unwrap()
}

fn allow_containment(listener: &UnixListener) {
    let (_, body) = exchange_http(listener, |line, _| {
        assert!(line.starts_with("POST /v5.0.0/libpod/pods/create "));
        ("201 Created", r#"{"Id":"pod-1"}"#.into())
    });
    let unit = serde_json::from_str::<serde_json::Value>(&body).unwrap()["name"]
        .as_str()
        .unwrap()
        .to_owned();
    exchange_http(listener, |line, _| {
        assert!(line.starts_with(&format!("GET /v5.0.0/libpod/pods/{unit}/json ")));
        (
            "200 OK",
            format!(r#"{{"CgroupPath":"/user.slice/{unit}.slice"}}"#),
        )
    });
}

fn allow_drop(listener: &UnixListener) {
    exchange_http(listener, |line, _| {
        assert!(line.starts_with("DELETE /v5.0.0/libpod/pods/wrqbuild"));
        ("204 No Content", String::new())
    });
}

#[test]
fn prepared_coverage_precedes_engine_entry_and_is_shared_by_joined_jobs() {
    let fixture = Fixture::new(IID);
    let (runner, listener) = fixture.contained();
    fixture
        .db()
        .execute("UPDATE coverage SET unknown_through_ms=1", [])
        .unwrap();
    let first = fixture.request(&runner, "first");
    allow_containment(&listener);
    wait_for(|| fixture.entered());
    let at_entry = fixture.pending();
    let joined = fixture.request(&runner, "joined");
    let after_join = fixture.pending();
    fixture.release();
    allow_drop(&listener);
    wait_for(|| first.result().is_some());
    assert_eq!(joined.result(), Some(Ok(())));
    assert_eq!(at_entry, [1], "durable when the engine starts");
    assert_eq!(
        after_join, at_entry,
        "joining does not reserve another scope"
    );
    assert!(cutoff(&runner).unwrap() > 1);
    assert_eq!(fixture.pending(), [] as [i64; 0]);

    let image = fixture.inputs.image(&runner.instance);
    fixture.fake.image(&image, fixture.tree.path());
    let mut requested = false;
    runner
        .builds
        .prepare_base_observed(
            "present",
            "job",
            &fixture.inputs,
            &BuildQuota::default(),
            |_| requested = true,
        )
        .unwrap();
    assert_eq!(fixture.fake.docker(&["image", "rm", &image]).code, 0);
    assert!(!requested);
    let reserved: i64 = fixture
        .db()
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name='pending'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(
        reserved, 1,
        "reusing the present output does not reserve a scope"
    );
}

#[test]
fn prepared_coverage_uncontained_success_stays_pending_after_reopen() {
    let fixture = Fixture::new("exit 0");
    let runner = fixture.runner();
    let build = fixture.request(&runner, "first");
    fixture.release();
    outcome(&build).unwrap();
    drop(runner);
    assert_eq!(cutoff(&fixture.runner()), None);
}

#[test]
fn prepared_coverage_lost_reply_stays_pending_after_reopen() {
    let fixture = Fixture::new("exit 0");
    let (runner, listener) = fixture.contained();
    let build = fixture.request(&runner, "first");
    allow_containment(&listener);
    fixture.release();
    assert!(outcome(&build)
        .unwrap_err()
        .message
        .contains("engine result unconfirmed"));
    drop(runner);
    assert_eq!(cutoff(&fixture.runner()), None);
}

#[test]
fn prepared_coverage_failed_settlement_stays_pending_after_reopen() {
    let fixture = Fixture::new(IID);
    let (runner, listener) = fixture.contained();
    let build = fixture.request(&runner, "first");
    allow_containment(&listener);
    wait_for(|| fixture.entered());
    fixture.db().execute_batch("CREATE TRIGGER fail_cutoff BEFORE UPDATE ON coverage BEGIN SELECT RAISE(ABORT, 'cutoff write failed'); END;").unwrap();
    fixture.release();
    allow_drop(&listener);
    outcome(&build).unwrap();
    fixture
        .db()
        .execute_batch("DROP TRIGGER fail_cutoff;")
        .unwrap();
    drop(runner);
    assert_eq!(cutoff(&fixture.runner()), None);
}

#[test]
fn prepared_coverage_overflow_marker_survives_definitive_settlement() {
    let fixture = Fixture::new(IID);
    let (runner, listener) = fixture.contained();
    fixture.fill_journal();
    let build = fixture.request(&runner, "first");
    allow_containment(&listener);
    wait_for(|| fixture.entered());
    let pending = fixture.pending();
    fixture.release();
    allow_drop(&listener);
    outcome(&build).unwrap();
    assert_eq!(pending.first(), Some(&-1));
    assert!(pending[1..].iter().copied().eq(1..=1024));
    assert_eq!(fixture.pending(), pending);
}

#[test]
fn prepared_coverage_failed_reservation_refuses_spawn() {
    for overflow in [false, true] {
        let fixture = Fixture::new("exit 0");
        let runner = fixture.runner();
        if overflow {
            fixture.fill_journal();
        }
        let before = fixture.pending();
        fixture.db().execute_batch("CREATE TRIGGER fail_insert BEFORE INSERT ON pending BEGIN SELECT RAISE(ABORT, 'scope write failed'); END;").unwrap();
        fixture.release();
        let build = fixture.request(&runner, "first");
        let result = outcome(&build);
        assert!(!fixture.entered(), "spawned without a durable reservation");
        assert!(result.unwrap_err().message.contains("scope write failed"));
        assert_eq!(fixture.pending(), before);
    }
}

#[test]
fn prepared_coverage_unavailable_is_not_untracked() {
    let fixture = Fixture::new("exit 0");
    fs::create_dir(fixture.root.path().join(JOURNAL)).unwrap();
    let runner = fixture.runner();
    assert!(runner.image_use_coverage().is_none());
    fixture.release();
    let build = fixture.request(&runner, "first");
    let result = outcome(&build);
    assert!(!fixture.entered());
    assert!(result.unwrap_err().message.contains("coverage unavailable"));
}
