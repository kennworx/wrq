use super::{
    bootstrap,
    registration::{acquire, gitea, github, receipt, Availability, Identity},
};
use crate::{
    gitea::launch::GiteaCiRequest, github_launch::GithubCiRequest, runner_transport::RunnerRequest,
    Job, Manager, SqliteStore,
};
use std::{fs, os::unix::fs::PermissionsExt, path::Path, sync::Barrier, thread};
use wrq_core::HostConfig;

fn fixture(root: &Path, github: bool) -> Job {
    let host = HostConfig::parse(
        r#"
[cpus]
general=[0,1,2,3]
tla=[4,5]
[memory]
total='32GiB'
reserve='2GiB'
[forges.hub]
kind='github'
repositories=['org/repo']
token_file='/manager/api-token'
job_label='wrq-ci'
image='actions-runner:current'
reuse_registration=true
[forges.tea]
kind='gitea'
api_url='https://git.example.test/api/v1'
token_file='/manager/api-token'
job_label='wrq-ci'
image='gitea-runner:current'
job_image='wrq-job:current'
"#,
    )
    .unwrap();
    let mut manager = Manager::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        host.clone(),
        30_000,
    )
    .unwrap();
    let mut job = manager
        .submit(&crate::manager_tests::submission(), 1)
        .unwrap();
    let labels = vec!["wrq-ci".into(), "cpu-2".into()];
    if github {
        let config = host.forges["hub"].as_github().unwrap();
        job.github_ci = Some(
            GithubCiRequest::from_waiting(
                config,
                "org/repo",
                11,
                12,
                labels,
                crate::forgejo_job::CiProfile {
                    cpus: 2,
                    memory_mib: 4096,
                },
                crate::github::RunnerImage::Ordinary(&config.image),
            )
            .unwrap(),
        );
    } else {
        job.gitea_ci = Some(GiteaCiRequest::from_waiting(
            host.forges["tea"].as_gitea().unwrap(),
            "org/repo",
            11,
            12,
            labels,
            2,
            4096,
        ));
    }
    job
}

fn next(job: &Job, number: u64) -> Job {
    let mut job = job.clone();
    job.attempt_number = number;
    job
}

pub(super) fn identity(job: &Job, id: u64, name: &str) -> Identity {
    if job.github_ci.is_some() {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let dir = root.path();
        let settings = serde_json::json!({
            "agentId": id, "agentName": name, "poolId": 1, "gitHubUrl": "https://github.com/o/r",
            "disableUpdate": true, "useV2Flow": true, "serverUrlV2": "https://runner.example",
            "workFolder": "_work"
        });
        fs::write(dir.join(".runner"), settings.to_string()).unwrap();
        fs::write(dir.join(".credentials"), format!(
            r#"{{"scheme":"OAuth","data":{{"clientId":"private-credential-{id}","authorizationUrl":"https://auth.example"}}}}"#
        )).unwrap();
        fs::write(dir.join(".credentials_rsaparams"),
            r#"{"d":"ZA==","dp":"ZHA=","dq":"ZHE=","exponent":"AQAB","inverseQ":"aXE=","modulus":"bQ==","p":"cA==","q":"cQ=="}"#).unwrap();
        let runner = github::Runner::read(dir, name, 1, "https://github.com/o/r").unwrap();
        Identity::Github(Box::new(runner))
    } else {
        Identity::Gitea(gitea::Runner {
            id,
            name: name.into(),
            address: "https://git.example.test".into(),
            uuid: format!("uuid-{id}"),
            token: format!("private-credential-{id}"),
            labels: vec![
                "wrq-ci:docker://image".into(),
                "cpu-2:docker://image".into(),
            ],
            ephemeral: false,
        })
    }
}

fn fresh(job: &Job, id: u64) {
    let secret = acquire(
        job,
        |_, _| panic!("expected no reusable identities"),
        |name| Ok(identity(job, id, name)),
    )
    .unwrap();
    let claim = receipt(job).unwrap();
    assert_eq!(claim.runner_id, id);
    assert_eq!(secret, identity(job, id, &claim.name).secret().unwrap());
}

fn reuse(job: &Job, id: u64) {
    let secret = acquire(
        job,
        |runner, _| {
            assert_eq!(runner, id);
            Ok(Availability::Ready)
        },
        |_| panic!("created instead of reusing"),
    )
    .unwrap();
    let claim = receipt(job).unwrap();
    assert_eq!(claim.runner_id, id);
    assert_eq!(secret, identity(job, id, &claim.name).secret().unwrap());
}

#[test]
fn registration_excludes_concurrent_dispatch_and_stale_release_after_restart() {
    for github in [true, false] {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let first = fixture(root.path(), github);
        let second = next(&first, 1);
        let both = Barrier::new(2);
        thread::scope(|scope| {
            scope.spawn(|| {
                both.wait();
                fresh(&first, 51);
            });
            both.wait();
            fresh(&second, 52);
        });
        // Reload from durable receipts, not from either launch's private copy.
        let old = receipt(&first).unwrap();
        let held = receipt(&second).unwrap();
        assert_ne!(old.name, held.name);
        assert!(acquire(&first, |_, _| unreachable!(), |_| unreachable!()).is_err());
        bootstrap::failed_start(&first);
        let mut third = next(&first, 2);
        if let Some(ci) = &mut third.github_ci {
            ci.labels.reverse();
        }
        if let Some(ci) = &mut third.gitea_ci {
            ci.labels.reverse();
        }
        reuse(&third, 51);
        assert_eq!(receipt(&third).unwrap().name, old.name);
        old.release().unwrap();
        // A delayed completion from the old attempt cannot return the new owner's lease.
        fresh(&next(&first, 3), 53);
        held.release().unwrap();
        reuse(&next(&first, 4), 52);
    }
}

#[test]
fn registration_skips_busy_and_retires_only_on_definitive_loss() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let first = fixture(root.path(), false);
    fresh(&first, 7);
    receipt(&first).unwrap().release().unwrap();
    let error = acquire(
        &next(&first, 1),
        |_, _| anyhow::bail!("lookup unavailable"),
        |_| panic!("blind recreation"),
    )
    .unwrap_err();
    assert!(error.to_string().contains("lookup unavailable"));
    let second = next(&first, 2);
    let busy = acquire(
        &second,
        |_, _| Ok(Availability::Busy),
        |name| Ok(identity(&second, 8, name)),
    )
    .unwrap();
    let claim = receipt(&second).unwrap();
    assert_eq!(busy, identity(&second, 8, &claim.name).secret().unwrap());
    let third = next(&first, 3);
    reuse(&third, 7);
    receipt(&third).unwrap().release().unwrap();
    let replacement = next(&first, 4);
    let replaced = acquire(
        &replacement,
        |_, _| Ok(Availability::Retired),
        |name| Ok(identity(&replacement, 9, name)),
    )
    .unwrap();
    let claim = receipt(&replacement).unwrap();
    assert_eq!(
        replaced,
        identity(&replacement, 9, &claim.name).secret().unwrap()
    );
    // The removed key cannot reappear when an old observation is replayed.
    receipt(&first).unwrap().release().unwrap();
    fresh(&next(&first, 5), 10);
    assert!(acquire(
        &next(&first, 6),
        |_, _| unreachable!(),
        |name| Ok(identity(&first, 8, name))
    )
    .unwrap_err()
    .to_string()
    .contains("already leased"));
}

#[test]
fn registration_distinguishes_group_scope_forge_image_repository_and_exact_labels() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let job = fixture(root.path(), true);
    fresh(&job, 1);
    receipt(&job).unwrap().release().unwrap();
    for n in 1..=7 {
        let mut other = next(&job, n);
        let ci = other.github_ci.as_mut().unwrap();
        match n {
            1 => ci.runner_group_id += 1,
            2 => ci.scope_prefix = "/orgs/org".into(),
            3 => ci.forge_name = Some("other".into()),
            4 => ci.image.push_str("-next"),
            5 => ci.repository = "org/another".into(),
            6 => ci.labels.push("priority-low".into()),
            _ => ci.api_url = "https://another.example.test/api/v3".into(),
        }
        fresh(&other, n + 1);
        fs::copy(bootstrap::path(&job), bootstrap::path(&other)).unwrap();
        assert!(receipt(&other).is_none());
    }
    reuse(&next(&job, 8), 1);
}

#[test]
fn registration_lost_create_and_failed_receipt_do_not_dispatch_or_replay() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let job = fixture(root.path(), true);
    let lost = acquire(
        &job,
        |_, _| unreachable!(),
        |_| anyhow::bail!("lost create reply"),
    );
    assert!(lost.unwrap_err().to_string().contains("lost create reply"));
    assert!(receipt(&job).is_none());
    assert!(acquire(&job, |_, _| unreachable!(), |_| panic!("replayed create")).is_err());
    let interrupted = next(&job, 1);
    let failed = acquire(
        &interrupted,
        |_, _| unreachable!(),
        |name| {
            // Fail receipt replacement after the lease itself has been durably saved.
            let path = bootstrap::path(&interrupted);
            fs::remove_file(&path)?;
            fs::create_dir(path)?;
            Ok(identity(&interrupted, 21, name))
        },
    );
    assert!(failed.is_err());
    assert!(receipt(&interrupted).is_none());
    fresh(&next(&job, 2), 22);
}

#[test]
fn registration_rejects_exposed_credentials_and_malformed_ownership() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let job = fixture(root.path(), false);
    fresh(&job, 7);
    let dir = root.path().join("registration-leases");
    let record = dir.join("registrations.sqlite");
    assert_eq!(
        fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(&record).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fs::set_permissions(&record, fs::Permissions::from_mode(0o644)).unwrap();
    bootstrap::failed_start(&job);
    assert!(receipt(&job)
        .unwrap()
        .release()
        .unwrap_err()
        .to_string()
        .contains("mode 600"));
    fs::set_permissions(&record, fs::Permissions::from_mode(0o600)).unwrap();
    // A failed release must not make the credential available on the next admission.
    fresh(&next(&job, 2), 8);
    let db = rusqlite::Connection::open(record).unwrap();
    db.execute_batch(
        "PRAGMA ignore_check_constraints=ON;
                      UPDATE registration SET state='private-credential-7' WHERE runner_id=7;",
    )
    .unwrap();
    drop(db);
    let error = acquire(&next(&job, 1), |_, _| unreachable!(), |_| unreachable!()).unwrap_err();
    assert!(!format!("{error:#}").contains("private-credential-7"));
}

#[test]
fn incomplete_runner_credentials_fail_closed_after_restart() {
    for github in [true, false] {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let job = fixture(root.path(), github);
        fresh(&job, u64::MAX);
        receipt(&job).unwrap().release().unwrap();
        let path = root.path().join("registration-leases/registrations.sqlite");
        let db = rusqlite::Connection::open(path).unwrap();
        let remove = if github {
            "DELETE FROM github_key"
        } else {
            "DELETE FROM gitea_label WHERE position=1"
        };
        assert_eq!(db.execute(remove, []).unwrap(), 1);
        drop(db);
        let retry = next(&job, 1);
        let result = acquire(
            &retry,
            |id, _| {
                assert_eq!(id, u64::MAX);
                Ok(Availability::Ready)
            },
            |_| panic!("incomplete credential must not trigger registration"),
        );
        assert!(result.is_err());
        assert!(receipt(&retry).is_none());
    }
}

#[test]
fn registration_lease_only_reaches_a_one_job_capable_host() {
    for github in [false, true] {
        let root = tempfile::tempdir_in("../../tmp").unwrap();
        let mut job = fixture(root.path(), github);
        let secret = acquire(
            &job,
            |_, _| unreachable!(),
            |name| Ok(identity(&job, 41, name)),
        )
        .unwrap();
        let claim = fs::read(bootstrap::path(&job)).unwrap();
        assert!(!claim
            .windows(b"private-credential".len())
            .any(|part| part == b"private-credential"));
        let expected = identity(&job, 41, &receipt(&job).unwrap().name)
            .secret()
            .unwrap();
        bootstrap::restore(&mut job, "/manager/api-token".into(), Some(secret));
        let mut request = RunnerRequest::new("runner-start", &job.id);
        request.job = Some(job);
        bootstrap::attach(&mut request);
        let wire = serde_json::to_string(&request).unwrap();
        assert!(!wire.contains("/manager/api-token"));
        assert!(!wire.contains("forge_bootstrap"));
        assert!(!format!("{request:?}").contains("private-credential"));
        let mut decoded: RunnerRequest = serde_json::from_str(&wire).unwrap();
        let mut job = decoded.job.take().unwrap();
        let mut legacy = job.clone();
        if let Some(ci) = &mut legacy.github_ci {
            ci.reuse_registration = false;
        }
        if let Some(ci) = &mut legacy.gitea_ci {
            ci.config.reuse_registration = false;
        }
        bootstrap::receive(&mut legacy, &decoded);
        assert!(bootstrap::strip(&mut legacy).1.is_none());
        bootstrap::receive(&mut job, &decoded);
        assert_eq!(bootstrap::strip(&mut job).1, Some(expected));
    }
}
