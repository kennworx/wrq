use super::*;
use crate::forge_adapter::{ForgeLifecycle, Forgejo};
use crate::http::HttpServer;
use std::{fs, sync::mpsc};

// HMAC-SHA256 with the key "key". The body deliberately does not describe a job.
const BODY: &str = "The quick brown fox jumps over the lazy dog";
const TAG: &str = "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8";

fn install(root: &Path, name: &str) {
    let hooks = root.join("webhooks");
    fs::create_dir_all(&hooks).unwrap();
    let path = hooks.join(name);
    fs::write(&path, "key\n").unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn deliver(http: &HttpServer, name: &str, header: &str, signature: &str, body: &str) -> u16 {
    let url = format!("http://{}/hooks/forges/{name}", http.address());
    match ureq::post(&url)
        .timeout(Duration::from_secs(2))
        .set(header, signature)
        .send_string(body)
    {
        Ok(reply) => reply.status(),
        Err(ureq::Error::Status(status, _)) => status,
        Err(error) => panic!("{error}"),
    }
}

// r[verify ci.forge-webhook]
#[tokio::test(start_paused = true)]
async fn webhook_during_poll_coalesces_and_reconciles_missed_jobs() {
    let dir = root();
    let fake = FakeForgejo::start(&[]);
    let mut config = host(&fake.url, &token_file(dir.path()), "/cfg");
    config.forgejo_mut("forgejo").unwrap().poll_interval_secs = 120;
    let mut manager = open(dir.path(), config);
    let mut http = HttpServer::bind("127.0.0.1:0", dir.path(), "test").unwrap();
    let wakes = http.take_wake();
    http.poll(&mut manager).unwrap();
    install(dir.path(), "forgejo");
    let (wake, ready) = mpsc::channel();
    manager.background_wake = Some(wake);
    let mut poller = Forgejo.poller();
    {
        let _hold = fake.handles.lock().unwrap();
        poller.step(&mut manager, 0);
        for _ in 0..2 {
            assert_eq!(
                deliver(&http, "forgejo", "X-Forgejo-Signature", TAG, BODY),
                202
            );
        }
        wakes.try_recv().unwrap();
        assert!(wakes.try_recv().is_err());
        http.poll(&mut manager).unwrap();
        poller.step(&mut manager, 0);
    }
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    poller.step(&mut manager, 0);
    assert!(manager.state.jobs.is_empty());
    fake.handles.lock().unwrap().push("new".into());
    tokio::time::advance(Duration::from_millis(999)).await;
    poller.step(&mut manager, 999);
    assert_eq!(
        poller.next_poll_in(wrq_runner::clock::std_instant()),
        Duration::from_millis(1)
    );
    tokio::time::advance(Duration::from_millis(1)).await;
    poller.step(&mut manager, 1000);
    ready.recv_timeout(Duration::from_secs(2)).unwrap();
    poller.step(&mut manager, 1000);
    assert!(manager.state.jobs.contains_key(&ci_job_id("new")));
    assert_eq!(fake.requests.load(Ordering::SeqCst), 2);
    fake.handles.lock().unwrap().push("missed".into());
    tokio::time::advance(Duration::from_secs(120)).await;
    drive_named_polls(poller.as_mut(), &mut manager, 121_000, |m| {
        m.state.jobs.contains_key(&ci_job_id("missed"))
    });
    assert_eq!(fake.requests.load(Ordering::SeqCst), 3);
    poller.finish();
}

#[test]
fn webhook_only_accepts_the_named_forges_proof_and_current_secret() {
    let dir = root();
    let config = HostConfig::parse(&format!("{HOST}\n\
        [forges.cloud]\nkind='github'\nrepositories=['owner/repo']\ntoken_file='/token'\njob_label='ci'\nimage='runner'\n\
        [forges.lab]\nkind='gitlab'\nprojects=['owner/repo']\ntoken_file='/token'\njob_label='ci'\nimage='runner'\n\
        [forges.gt]\nkind='gitea'\napi_url='https://git.example.org/api/v1'\ntoken_file='/token'\njob_label='ci'\nimage='runner'\njob_image='job'\n")).unwrap();
    let mut pool = crate::pool_config_tests::pool(&["linux/amd64", "linux/amd64"]);
    pool.hosts.get_mut("1").unwrap().ledger.reload(config);
    let mut manager = open_pool(dir.path(), pool);
    let mut http = HttpServer::bind("127.0.0.1:0", dir.path(), "test").unwrap();
    http.poll(&mut manager).unwrap();
    let hub = "X-Hub-Signature-256";
    let tag = format!("sha256={TAG}");
    assert_eq!(deliver(&http, "cloud", hub, &tag, BODY), 403);
    for name in ["cloud", "lab", "gt", "unknown"] {
        install(dir.path(), name);
    }
    assert_eq!(deliver(&http, "unknown", hub, &tag, BODY), 403);
    assert_eq!(
        deliver(&http, "cloud", hub, &tag, &"a".repeat(1024 * 1024 + 1)),
        413
    );
    assert_eq!(deliver(&http, "cloud/extra", hub, &tag, BODY), 403);
    assert_eq!(deliver(&http, "cloud", hub, &tag, "changed"), 403);
    assert_eq!(deliver(&http, "cloud", hub, TAG, BODY), 403);
    assert_eq!(
        deliver(
            &http,
            "cloud",
            hub,
            &format!("sha256={}", "x".repeat(64)),
            BODY
        ),
        403
    );
    assert_eq!(deliver(&http, "cloud", "X-Gitlab-Token", "key", BODY), 403);
    assert_eq!(deliver(&http, "lab", "X-Gitlab-Token", "wrong", BODY), 403);
    http.poll(&mut manager).unwrap();
    assert!(manager.forge_wakes.is_empty());
    assert_eq!(deliver(&http, "cloud", hub, &tag, BODY), 202);
    fs::write(dir.path().join("webhooks/cloud"), "rotated").unwrap();
    assert_eq!(deliver(&http, "cloud", hub, &tag, BODY), 403);
    http.poll(&mut manager).unwrap();
    assert_eq!(manager.forge_wakes.pop_first().as_deref(), Some("cloud"));
    assert!(manager.forge_wakes.is_empty());
    assert_eq!(deliver(&http, "lab", "X-Gitlab-Token", "key", BODY), 202);
    assert_eq!(deliver(&http, "gt", "X-Gitea-Signature", TAG, BODY), 202);
    http.poll(&mut manager).unwrap();
    assert_eq!(manager.forge_wakes, ["gt".into(), "lab".into()].into());
}
