use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, thread, time::Duration};

use serde_json::{json, Value};
use wrq_core::HostConfig;
use wrq_runner::test_http::{Header, Request, Response, Server};

use crate::{
    forge::gitlab_registry::acquire, gitlab::api::GitlabRunnerToken, gitlab_launch::GitlabCiRequest,
};

const API_TOKEN: &str = "glpat-manager-only";
const RUNNER_TOKEN: &str = "glrt-registration";
const LIST: &str = "/api/v4/projects/42/runners?type=project_type&per_page=100";
const RESET: &str = "/api/v4/runners/77/reset_authentication_token";
const RUNNER: &str = "/api/v4/runners/77";

struct Registry {
    root: tempfile::TempDir,
    server: Server,
    ci: GitlabCiRequest,
}

impl Registry {
    fn new() -> Self {
        let server = Server::http("127.0.0.1:0").unwrap();
        let host = HostConfig::parse(&format!(
            "[cpus]\ngeneral=[0,1]\ntla=[2,3]\n\
             [memory]\ntotal='16GiB'\nreserve='2GiB'\n\
             [forges.gitlab]\nkind='gitlab'\napi_url='http://{}/api/v4'\n\
             projects=['group/repo']\ntoken_file='/never/read'\njob_label='wrq-ci'\nimage='runner'\n",
            server.server_addr()
        ))
        .unwrap();
        let ci = GitlabCiRequest::from_waiting(
            host.forges["gitlab"].as_gitlab().unwrap(),
            "group/repo",
            42,
            1,
            2,
            vec!["wrq-ci".into(), "cpu-2".into()],
            2,
            2048,
        )
        .unwrap();
        Self {
            root: tempfile::tempdir_in("../../tmp").unwrap(),
            server,
            ci,
        }
    }

    fn get(&self, serve: impl FnOnce()) -> anyhow::Result<GitlabRunnerToken> {
        thread::scope(|scope| {
            let job = scope.spawn(|| acquire(self.root.path(), &self.ci, API_TOKEN));
            serve();
            job.join().unwrap()
        })
    }

    fn request(&self, method: &str, path: &str) -> Request {
        let req = self
            .server
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(req.method().as_str(), method);
        assert_eq!(req.url(), path);
        let auth = req
            .headers()
            .iter()
            .find(|h| h.field.equiv("PRIVATE-TOKEN"));
        if path.ends_with("/verify") {
            assert!(auth.is_none());
        } else {
            assert_eq!(auth.unwrap().value.as_str(), API_TOKEN);
        }
        req
    }

    fn record(&self) -> PathBuf {
        self.root.path().join("gitlab-runners/registrations.sqlite")
    }

    fn create(&self, id: u64) -> String {
        let mut req = self.request("POST", "/api/v4/user/runners");
        let body: Value = serde_json::from_reader(req.as_reader()).unwrap();
        assert_eq!(body["project_id"], self.ci.project_id);
        assert_eq!(body["tag_list"], json!(["cpu-2", "wrq-ci"]));
        assert_eq!(body["locked"], true);
        assert_eq!(body["run_untagged"], false);
        let description = body["description"].as_str().unwrap();
        let intent = rusqlite::Connection::open(self.record())
            .unwrap()
            .query_row(
                "SELECT state='intent' AND runner_id IS NULL AND token IS NULL
             FROM gitlab_registration WHERE description=?",
                [description],
                |row| row.get::<_, bool>(0),
            )
            .unwrap();
        assert!(intent);
        reply(req, 201, json!({"id": id, "token": RUNNER_TOKEN}));
        description.to_owned()
    }

    fn register(&self) -> String {
        let mut description = String::new();
        let runner = self.get(|| description = self.create(77)).unwrap();
        assert_eq!(runner.runner_id, 77);
        assert_eq!(runner.token, RUNNER_TOKEN);
        assert!(!format!("{runner:?}").contains(RUNNER_TOKEN));
        description
    }

    fn verify(&self, description: &str, token: &str, status: u16) {
        reply(self.request("GET", RUNNER), 200, details(description));
        let mut verify = self.request("POST", "/api/v4/runners/verify");
        let body: Value = serde_json::from_reader(verify.as_reader()).unwrap();
        assert_eq!(body["token"], token);
        let system_id = body["system_id"].as_str().unwrap();
        assert!(system_id.starts_with("r_") && system_id.len() == 14);
        reply(verify, status, json!({"id": 77, "token": token}));
    }
}

fn reply(request: Request, status: u16, body: Value) {
    request
        .respond(Response::from_string(body.to_string()).with_status_code(status))
        .unwrap();
}

fn details(description: &str) -> Value {
    json!({
        "id": 77, "description": description, "runner_type": "project_type",
        "projects": [{"id": 42}], "locked": true, "paused": false,
        "run_untagged": false, "tag_list": ["wrq-ci", "cpu-2"]
    })
}

// r[verify ci.gitlab-launch]
#[test]
fn concurrent_jobs_share_one_private_registration_across_reordered_tags() {
    let reg = Registry::new();
    let mut next = reg.ci.clone();
    next.job_id += 1;
    next.labels.reverse();
    next.labels.push("cpu-2".into());
    next.api_url.push('/');
    thread::scope(|scope| {
        let first = scope.spawn(|| acquire(reg.root.path(), &reg.ci, API_TOKEN));
        let second = scope.spawn(|| acquire(reg.root.path(), &next, API_TOKEN));
        let description = reg.create(77);
        reg.verify(&description, RUNNER_TOKEN, 200);
        for job in [first, second] {
            let runner = job.join().unwrap().unwrap();
            assert_eq!(runner.runner_id, 77);
            assert_eq!(runner.token, RUNNER_TOKEN);
        }
    });
    let record = reg.record();
    assert_eq!(
        record.metadata().unwrap().permissions().mode() & 0o777,
        0o600
    );
    let db = rusqlite::Connection::open(record).unwrap();
    let ready = db.query_row(
        "SELECT count(*)=1 AND state='ready' AND runner_id=77 AND token=? FROM gitlab_registration",
        [RUNNER_TOKEN], |row| row.get::<_, bool>(0),
    ).unwrap();
    assert!(ready);
    assert!(!fs::read(reg.record())
        .unwrap()
        .windows(API_TOKEN.len())
        .any(|part| part == API_TOKEN.as_bytes()));
}

#[test]
fn independent_registration_per_forge_api_project_and_exact_tag_set() {
    let mut reg = Registry::new();
    reg.register();
    let original = reg.ci.clone();
    for (id, path) in [
        (2, "/api/v4"),
        (3, "/other/api/v4"),
        (4, "/api/v4"),
        (5, "/api/v4"),
    ] {
        reg.ci.clone_from(&original);
        match id {
            2 => reg.ci.forge_name = Some("other".into()),
            3 => reg.ci.api_url = format!("http://{}{path}", reg.server.server_addr()),
            4 => reg.ci.project_id = 43,
            _ => reg.ci.labels = vec!["wrq-ci".into()],
        }
        let runner = reg
            .get(|| {
                let mut req = reg.request("POST", &format!("{path}/user/runners"));
                let body: Value = serde_json::from_reader(req.as_reader()).unwrap();
                assert_eq!(body["project_id"], reg.ci.project_id);
                if id == 5 {
                    assert_eq!(body["tag_list"], json!(["wrq-ci"]));
                }
                reply(req, 201, json!({"id": id, "token": RUNNER_TOKEN}));
            })
            .unwrap();
        assert_eq!(runner.runner_id, id);
    }
}

#[test]
fn reset_refusal_does_not_replace_a_runner_or_disclose_the_response() {
    let reg = Registry::new();
    let description = reg.register();
    let error = reg
        .get(|| {
            reg.verify(&description, RUNNER_TOKEN, 403);
            reply(
                reg.request("POST", RESET),
                404,
                json!({"message": API_TOKEN}),
            );
        })
        .unwrap_err();
    assert!(error.to_string().contains("HTTP 404"));
    assert!(!format!("{error:#}").contains(API_TOKEN));
    let reused = reg
        .get(|| reg.verify(&description, RUNNER_TOKEN, 200))
        .unwrap();
    assert_eq!(reused.runner_id, 77);
    assert_eq!(reused.token, RUNNER_TOKEN);
}

#[test]
fn reset_connection_loss_redacts_the_api_token() {
    use std::{io::Read, net::TcpListener};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/api/v4", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket.read_exact(&mut [0; 1]).unwrap();
    });
    let api = crate::gitlab::api::RunnerApi::new(&base, API_TOKEN);
    let error = api.reset(77).unwrap_err();
    server.join().unwrap();
    assert_eq!(error.to_string(), "GitLab runner token reset failed");
    assert!(!format!("{error:#}").contains(API_TOKEN));
}

#[test]
fn expired_or_rotated_credentials_reset_in_place_and_lost_reset_can_retry() {
    let reg = Registry::new();
    let description = reg.register();
    let error = reg
        .get(|| {
            reg.verify(&description, RUNNER_TOKEN, 403);
            reply(
                reg.request("POST", RESET),
                201,
                json!({"token": {"invalid": API_TOKEN}}),
            );
        })
        .unwrap_err();
    assert!(!format!("{error:#}").contains(API_TOKEN));
    let runner = reg
        .get(|| {
            reg.verify(&description, RUNNER_TOKEN, 403);
            reply(
                reg.request("POST", RESET),
                201,
                json!({"token": "glrt-renewed"}),
            );
        })
        .unwrap();
    assert_eq!(runner.runner_id, 77);
    assert_eq!(runner.token, "glrt-renewed");
    let reused = reg
        .get(|| reg.verify(&description, "glrt-renewed", 200))
        .unwrap();
    assert_eq!(reused.token, runner.token);
    let replacement = reg
        .get(|| {
            reg.request("GET", RUNNER)
                .respond(Response::empty(404))
                .unwrap();
            assert_ne!(reg.create(78), description);
        })
        .unwrap();
    assert_eq!(replacement.runner_id, 78);
}

#[test]
fn policy_drift_and_indeterminate_verification_fail_closed_without_replacing() {
    let reg = Registry::new();
    let description = reg.register();
    for (field, value) in [
        ("tag_list", json!(["wrq-ci", "cpu-2", "other"])),
        ("projects", json!([{"id":42},{"id":43}])),
        ("description", json!("other")),
        ("locked", json!(false)),
        ("paused", json!(true)),
        ("run_untagged", json!(true)),
    ] {
        let mut drifted = details(&description);
        drifted[field] = value;
        let error = reg
            .get(|| reply(reg.request("GET", RUNNER), 200, drifted))
            .unwrap_err();
        assert!(error.to_string().contains("no longer matches"));
    }
    let error = reg
        .get(|| reg.verify(&description, RUNNER_TOKEN, 503))
        .unwrap_err();
    assert!(!format!("{error:#}").contains(RUNNER_TOKEN));
    let error = reg
        .get(|| {
            reply(reg.request("GET", RUNNER), 200, details(&description));
            reply(
                reg.request("POST", "/api/v4/runners/verify"),
                200,
                json!({"id": 78}),
            );
        })
        .unwrap_err();
    assert!(error.to_string().contains("another runner"));
    assert_eq!(
        reg.get(|| reg.verify(&description, RUNNER_TOKEN, 200))
            .unwrap()
            .runner_id,
        77
    );
}

#[test]
fn lost_create_reply_reconciles_exact_intent_across_pages_before_resetting() {
    let reg = Registry::new();
    let mut description = String::new();
    let error = reg
        .get(|| {
            let mut req = reg.request("POST", "/api/v4/user/runners");
            let body: Value = serde_json::from_reader(req.as_reader()).unwrap();
            description = body["description"].as_str().unwrap().to_owned();
            reply(req, 201, json!({"id": RUNNER_TOKEN}));
        })
        .unwrap_err();
    assert!(!format!("{error:#}").contains(RUNNER_TOKEN));
    let error = reg
        .get(|| {
            reply(
                reg.request("GET", LIST),
                200,
                json!([
                    {"id": 77, "description": description}, {"id": 88, "description": description}
                ]),
            );
        })
        .unwrap_err();
    assert!(error.to_string().contains("ambiguous"));
    let runner = reg
        .get(|| {
            let page = "/api/v4/projects/42/runners?page=2";
            let link = Header::from_bytes("Link", format!("<{page}>; rel=\"next\"")).unwrap();
            let other = json!([{"id": 99, "description": format!("{description}-other")}]);
            reg.request("GET", LIST)
                .respond(Response::from_string(other.to_string()).with_header(link))
                .unwrap();
            reply(
                reg.request("GET", page),
                200,
                json!([{"id": 77, "description": description}]),
            );
            reply(reg.request("GET", RUNNER), 200, details(&description));
            reply(
                reg.request("POST", RESET),
                200,
                json!({"token": "glrt-recovered"}),
            );
        })
        .unwrap();
    assert_eq!(runner.runner_id, 77);
    assert_eq!(runner.token, "glrt-recovered");
    assert_eq!(
        reg.get(|| reg.verify(&description, &runner.token, 200))
            .unwrap()
            .token,
        runner.token
    );
}

#[test]
fn save_failure_rolls_back_creation_and_retries_from_durable_intent() {
    let reg = Registry::new();
    let dir = reg.root.path().join("gitlab-runners");
    let moved = reg.root.path().join("temporarily-unavailable");
    let error = reg
        .get(|| {
            let req = reg.request("POST", "/api/v4/user/runners");
            fs::rename(&dir, &moved).unwrap();
            reply(req, 201, json!({"id": 77, "token": RUNNER_TOKEN}));
            reg.request("DELETE", RUNNER)
                .respond(Response::empty(204))
                .unwrap();
        })
        .unwrap_err();
    assert!(error.to_string().contains("save GitLab runner credentials"));
    assert!(!format!("{error:#}").contains(RUNNER_TOKEN));
    fs::rename(moved, dir).unwrap();
    let runner = reg
        .get(|| {
            reply(reg.request("GET", LIST), 200, json!([]));
            reg.create(78);
        })
        .unwrap();
    assert_eq!(runner.runner_id, 78);
}

#[test]
fn unsafe_or_malformed_registry_never_exposes_secrets_or_recreates() {
    let reg = Registry::new();
    reg.register();
    let path = reg.record();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    let error = acquire(reg.root.path(), &reg.ci, API_TOKEN).unwrap_err();
    assert!(error.to_string().contains("mode 600"));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA ignore_check_constraints=ON")
        .unwrap();
    db.execute("UPDATE gitlab_registration SET state=?", [RUNNER_TOKEN])
        .unwrap();
    drop(db);
    let error = acquire(reg.root.path(), &reg.ci, API_TOKEN).unwrap_err();
    assert!(!format!("{error:#}").contains(RUNNER_TOKEN));
    assert!(reg.server.try_recv().unwrap().is_none());
}
