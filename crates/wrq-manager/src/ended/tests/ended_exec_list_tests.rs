use super::{ledger, records, write_jobs, Fixture};
use crate::{ended_exec_list, ended_read, jobs::ListViewCache, manager::snapshot_ls, Job, Request};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use serde_json::Value;
use std::collections::BTreeSet;

fn snapshot(fixture: &Fixture, jobs: Vec<Job>) -> crate::jobs::ListSnapshot {
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    fixture.configure(move |coordinator| {
        for job in jobs {
            coordinator.state.jobs.insert(job.id.clone(), job);
        }
        send.send(ListViewCache::default().publish(&mut coordinator.state, "fixture"))
            .unwrap();
    });
    receive.recv().unwrap()
}

fn template(fixture: &Fixture) -> Job {
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    fixture.configure(move |coordinator| {
        send.send(coordinator.state.jobs["job-1"].clone()).unwrap();
    });
    receive.recv().unwrap()
}

#[test]
fn ended_exec_list_ready_row_preserves_required_submission_fields() {
    let fixture = Fixture::with_state(|_| {});
    let mut jobs = records(1, &template(&fixture));
    jobs[0].args = vec![String::new(), "--opt".into(), "--opt".into()];
    jobs[0].tree = "/tree/./exact/".into();
    jobs[0].archive_sha256 = Some("archive digest".into());
    jobs[0].source_tree_sha256 = Some("source digest".into());
    jobs[0].job_file.push_str("\n[jobs.gate.sidecars.db]\n");
    jobs[0].meter.used_at_ms = 253_402_300_799_999;
    jobs[0].meter.noted_ms = 31;
    let snapshot = snapshot(&fixture, jobs.clone());
    let db = ledger(&fixture);
    write_jobs(&db, &jobs);
    let read = ended_read::open(fixture.root.path()).unwrap();
    read.authorizer(Some(|context: AuthContext<'_>| match context.action {
        AuthAction::Read {
            table_name: "ledger_job",
            ..
        } => Authorization::Deny,
        _ => Authorization::Allow,
    }))
    .unwrap();
    let _denied = read
        .prepare("SELECT record_id FROM ledger_job")
        .unwrap_err();
    let mut request = Request::new("ls");
    request.id = Some(jobs[0].id.clone());
    request.worktree = Some("/alias".into());
    let mut expected = snapshot_ls(&snapshot, &request).unwrap().jobs.remove(0);
    let actual = ended_exec_list::read(&read, &snapshot, &request, &jobs[0].id)
        .unwrap()
        .expect("ready projected job without the payload");
    assert!(actual.metered);
    let actual = actual.comparison_value().unwrap();
    assert_eq!(actual["meter"]["used_at"], "9999-12-31T23:59:59.999Z");
    assert_eq!(actual["meter"]["noted_at"], "1970-01-01T00:00:00.031Z");
    assert_eq!(expected.name, "alias-2");
    expected.original_selection = None;
    assert_eq!(actual, serde_json::to_value(expected).unwrap());
    db.execute(
        "UPDATE ended_jobs SET meter_cpu_ms=NULL WHERE id=?1",
        [&jobs[0].id],
    )
    .unwrap();
    let error = ended_exec_list::read(&read, &snapshot, &request, &jobs[0].id)
        .err()
        .unwrap();
    assert!(error.to_string().contains("missing projected meter_cpu_ms"));
}

#[test]
fn ended_exec_list_preserves_exact_overload_freeze_without_payload() {
    let fixture = Fixture::with_state(|_| {});
    let mut jobs = records(5, &template(&fixture));
    let attempt = jobs[0].attempt.take().unwrap();
    for (job, freeze) in jobs[1..].iter_mut().zip([
        None,
        Some(wrq_runner::FreezeTime::default()),
        Some(wrq_runner::FreezeTime {
            since_ms: Some(253_402_300_799_999),
            total_ms: u64::MAX - 1,
            last_unfreeze_ms: Some(253_402_300_799_997),
            control_revision: Some(u64::MAX - 3),
            ..Default::default()
        }),
        Some(wrq_runner::FreezeTime {
            since_ms: None,
            total_ms: 17,
            last_unfreeze_ms: Some(0),
            control_revision: Some(0),
            ..Default::default()
        }),
    ]) {
        job.attempt = Some(crate::AttemptStatus {
            overload_freeze: freeze,
            ..attempt.clone()
        });
    }
    let db = ledger(&fixture);
    write_jobs(&db, &jobs);
    let snapshot = snapshot(&fixture, jobs.clone());
    let request = Request::new("ls");
    let read = ended_read::open(fixture.root.path()).unwrap();
    read.authorizer(Some(|context: AuthContext<'_>| match context.action {
        AuthAction::Read {
            table_name: "ledger_job",
            ..
        } => Authorization::Deny,
        _ => Authorization::Allow,
    }))
    .unwrap();
    let _denied = read
        .prepare("SELECT record_id FROM ledger_job")
        .unwrap_err();
    let expected_jobs = snapshot_ls(&snapshot, &request)
        .unwrap()
        .jobs
        .into_iter()
        .filter(|job| job.phase == wrq_runner::Phase::Ended)
        .collect::<Vec<_>>();
    assert_eq!(expected_jobs.len(), jobs.len());
    for expected in expected_jobs {
        let actual = ended_exec_list::read(&read, &snapshot, &request, &expected.id)
            .unwrap()
            .expect("ready without a payload read")
            .comparison_value()
            .unwrap();
        let expected = serde_json::to_value(expected).unwrap();
        assert_eq!(actual["attempt"], expected["attempt"], "{}", expected["id"]);
    }
}

// r[verify storage.ended-reads]
#[test]
fn ended_exec_list_preserves_exact_ordered_steps_without_payload() {
    let fixture = Fixture::with_state(|_| {});
    let mut jobs = records(3, &template(&fixture));
    jobs[1].attempt = jobs[0].attempt.clone();
    let repeated = wrq_runner::Step {
        timestamp_ms: 253_402_300_799_999,
        depth: u32::MAX,
        name: "雨\n\0e\u{301}".into(),
        status: "failed (exit 7) in 1s".into(),
    };
    jobs[0].attempt.as_mut().unwrap().steps = vec![
        repeated.clone(),
        wrq_runner::Step {
            timestamp_ms: 0,
            depth: 0,
            name: String::new(),
            status: String::new(),
        },
        repeated,
        // A distinct final step makes reversing the order observable despite the duplicate.
        wrq_runner::Step {
            timestamp_ms: 7,
            depth: 2,
            name: "final step".into(),
            status: "passed in 1s".into(),
        },
    ];
    let db = ledger(&fixture);
    write_jobs(&db, &jobs);
    let snapshot = snapshot(&fixture, jobs.clone());
    let request = Request::new("ls");
    let read = ended_read::open(fixture.root.path()).unwrap();
    read.authorizer(Some(|context: AuthContext<'_>| match context.action {
        AuthAction::Read {
            table_name: "ledger_job",
            ..
        } => Authorization::Deny,
        _ => Authorization::Allow,
    }))
    .unwrap();
    let _denied = read
        .prepare("SELECT record_id FROM ledger_job")
        .unwrap_err();
    let expected = snapshot_ls(&snapshot, &request).unwrap();
    for job in jobs {
        let legacy = expected.jobs.iter().find(|row| row.id == job.id).unwrap();
        let legacy = serde_json::to_value(legacy).unwrap();
        let typed = ended_exec_list::read(&read, &snapshot, &request, &job.id)
            .unwrap()
            .expect("ready without a payload read")
            .comparison_value()
            .unwrap();
        assert_eq!(typed["attempt"], legacy["attempt"], "{}", job.id);
    }
}

#[test]
fn ended_exec_list_preserves_exact_series_memory_without_payload() {
    let fixture = Fixture::with_state(|_| {});
    let mut jobs = records(3, &template(&fixture));
    jobs[1].attempt = jobs[0].attempt.clone();
    jobs[2].attempt = None;
    let attempt = jobs[0].attempt.as_mut().unwrap();
    attempt.cpu_history.points = vec![(9, 21)];
    attempt.series = [u64::MAX, 0, 19, 23]
        .into_iter()
        .map(|memory| crate::model::ResourceSample {
            // Equal timestamps and CPU values must not collapse distinct positions.
            timestamp_ms: u64::MAX,
            cpu_millis: u64::MAX - 1,
            memory,
            containers: std::collections::BTreeMap::new(),
        })
        .collect();
    attempt.series[0].containers.extend([
        (
            "db/primary".into(),
            wrq_runner::ContainerMemory {
                anon_mib: u64::MAX,
                file_mib: u64::MAX - 1,
                active_file_mib: 1 << 63,
                current_mib: (1 << 63) - 1,
                container_name: Some("runtime.db".into()),
            },
        ),
        ("sidecar".into(), wrq_runner::ContainerMemory::default()),
    ]);
    attempt.series[2].containers.insert(
        "db/primary".into(),
        wrq_runner::ContainerMemory {
            current_mib: 17,
            container_name: Some(String::new()),
            ..Default::default()
        },
    );
    let db = ledger(&fixture);
    write_jobs(&db, &jobs);
    let snapshot = snapshot(&fixture, jobs.clone());
    let request = Request::new("ls");
    let read = ended_read::open(fixture.root.path()).unwrap();
    deny_payload_reads(&read);
    let expected = snapshot_ls(&snapshot, &request).unwrap();
    for job in &jobs {
        let legacy = expected.jobs.iter().find(|row| row.id == job.id).unwrap();
        let legacy = serde_json::to_value(legacy).unwrap();
        let typed = ended_exec_list::read(&read, &snapshot, &request, &job.id)
            .unwrap()
            .expect("ready without a payload read")
            .comparison_value()
            .unwrap();
        assert_eq!(typed["attempt"], legacy["attempt"], "{}", job.id);
        if job.id == jobs[0].id {
            for position in [1, 3] {
                assert!(typed["attempt"]["series"][position]
                    .get("containers")
                    .is_none());
            }
        }
    }
}

#[test]
fn ended_exec_list_preserves_attempt_status_without_payload() {
    let fixture = Fixture::with_state(|_| {});
    let mut jobs = records(4, &template(&fixture));
    let attempt = jobs[0].attempt.take().unwrap();
    for (job, (frozen, pause_requested, runner_instance, oom_reason)) in jobs[1..].iter_mut().zip([
        (false, false, None, None),
        (true, true, Some(""), Some("")),
        (
            true,
            true,
            Some("runner-42"),
            Some("job quota exceeded\nby 1 MiB"),
        ),
    ]) {
        job.frozen = !frozen;
        job.pause_requested = !pause_requested;
        job.attempt = Some(crate::AttemptStatus {
            frozen,
            pause_requested,
            runner_instance: runner_instance.map(str::to_owned),
            oom_reason: oom_reason.map(str::to_owned),
            ..attempt.clone()
        });
    }
    let db = ledger(&fixture);
    write_jobs(&db, &jobs);
    let snapshot = snapshot(&fixture, jobs.clone());
    let request = Request::new("ls");
    let read = ended_read::open(fixture.root.path()).unwrap();
    deny_payload_reads(&read);
    let expected = snapshot_ls(&snapshot, &request).unwrap();
    for (index, job) in jobs.iter().enumerate() {
        let typed = ended_exec_list::read(&read, &snapshot, &request, &job.id)
            .unwrap()
            .expect("ready without a payload read")
            .comparison_value()
            .unwrap();
        let mut legacy = expected
            .jobs
            .iter()
            .find(|row| row.id == job.id)
            .unwrap()
            .clone();
        legacy.original_selection = None;
        assert_eq!(typed, serde_json::to_value(legacy).unwrap(), "{}", job.id);
        let attempt = &typed["attempt"];
        match index {
            0 => assert_eq!(typed.get("attempt"), Some(&Value::Null)),
            1 => {
                assert_eq!(attempt["frozen"], false);
                assert_eq!(attempt["pause_requested"], false);
                assert_eq!(attempt.get("runner_instance"), None);
                assert_eq!(attempt.get("oom_reason"), Some(&Value::Null));
            }
            2 => {
                assert_eq!(attempt["runner_instance"], "");
                assert_eq!(attempt["oom_reason"], "");
            }
            _ => {
                assert_eq!(attempt["frozen"], true);
                assert_eq!(attempt["pause_requested"], true);
                assert_eq!(attempt["runner_instance"], "runner-42");
                assert_eq!(attempt["oom_reason"], "job quota exceeded\nby 1 MiB");
            }
        }
    }
}

#[test]
fn ended_exec_list_preserves_retained_run_without_payload() {
    let fixture = Fixture::with_state(|_| {});
    let mut jobs = records(4, &template(&fixture));
    jobs[2].run = crate::history::RunTrack {
        id: "retained\0run".into(),
        started_ms: Some(253_402_300_799_999),
        paused_ms: u64::MAX - 1,
        resumed_ms: Some(57),
        spec_hash: Some("spec-hash".into()),
        config_hash: Some("config-hash".into()),
    };
    jobs[3].run.started_ms = Some(0);
    jobs[3].run.config_hash = Some(String::new());
    let db = ledger(&fixture);
    write_jobs(&db, &jobs);
    let snapshot = snapshot(&fixture, jobs.clone());
    let request = Request::new("ls");
    let read = ended_read::open(fixture.root.path()).unwrap();
    deny_payload_reads(&read);
    let expected = snapshot_ls(&snapshot, &request).unwrap();
    for job in &jobs {
        let mut legacy = expected
            .jobs
            .iter()
            .find(|row| row.id == job.id)
            .unwrap()
            .clone();
        legacy.original_selection = None;
        let typed = ended_exec_list::read(&read, &snapshot, &request, &job.id)
            .unwrap()
            .expect("ready without a payload read")
            .comparison_value()
            .unwrap();
        assert!(typed["run"].get("resumed_at").is_none());
        assert_eq!(typed, serde_json::to_value(legacy).unwrap(), "{}", job.id);
    }
}

#[test]
fn ended_exec_list_preserves_retained_checkpoint_without_payload() {
    let fixture = Fixture::with_state(|_| {});
    let mut jobs = records(4, &template(&fixture));
    for (job, (engine, fingerprint, bytes)) in jobs[1..].iter_mut().zip([
        ("tlx", Some(u64::MAX), Some(0)),
        ("tlc", None, None),
        ("tlc", Some(0), Some(u64::MAX)),
    ]) {
        job.job_file = format!(
            "[jobs.{}]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']\nengine='{engine}'",
            job.name
        );
        job.checkpoint = Some(wrq_runner::Checkpoint {
            attempt: "retained\0attempt".into(),
            recovery: wrq_runner::Recovery {
                cpus: 7,
                fingerprint,
            },
        });
        job.checkpoint_bytes = bytes;
    }
    let db = ledger(&fixture);
    write_jobs(&db, &jobs);
    let snapshot = snapshot(&fixture, jobs.clone());
    let request = Request::new("ls");
    let read = ended_read::open(fixture.root.path()).unwrap();
    deny_payload_reads(&read);
    let expected = snapshot_ls(&snapshot, &request).unwrap();
    for (job, workers) in jobs.iter().zip([None, None, Some(7), Some(7)]) {
        let mut legacy = expected
            .jobs
            .iter()
            .find(|row| row.id == job.id)
            .unwrap()
            .clone();
        legacy.original_selection = None;
        assert_eq!(legacy.checkpoint, job.checkpoint);
        assert_eq!(legacy.checkpoint_bytes, job.checkpoint_bytes);
        assert_eq!(legacy.checkpoint_workers, workers);
        let typed = ended_exec_list::read(&read, &snapshot, &request, &job.id)
            .unwrap()
            .expect("ready without a payload read")
            .comparison_value()
            .unwrap();
        assert_eq!(typed, serde_json::to_value(legacy).unwrap(), "{}", job.id);
    }
}

#[test]
fn ended_exec_list_preserves_retained_resume_without_payload() {
    use wrq_core::Size;

    let fixture = Fixture::with_state(|_| {});
    let options = [
        None,
        Some(crate::Resume::default()),
        Some(crate::Resume {
            size: Some(Size::Small),
            ..Default::default()
        }),
        Some(crate::Resume {
            size: Some(Size::Medium),
            timeout_secs: Some(0),
            memory_mib: Some(u64::MAX),
        }),
        Some(crate::Resume {
            size: Some(Size::Big),
            timeout_secs: Some(u64::MAX),
            memory_mib: Some(0),
        }),
    ];
    let mut jobs = records(options.len().try_into().unwrap(), &template(&fixture));
    for (job, resume) in jobs.iter_mut().zip(&options) {
        job.resume.clone_from(resume);
        // The resolved model size must not substitute for the saved resume size.
        job.job_file = format!(
            "[jobs.{}]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']\nsize='big'",
            job.name
        );
    }
    let db = ledger(&fixture);
    write_jobs(&db, &jobs);
    let snapshot = snapshot(&fixture, jobs.clone());
    let request = Request::new("ls");
    let read = ended_read::open(fixture.root.path()).unwrap();
    deny_payload_reads(&read);
    let expected = snapshot_ls(&snapshot, &request).unwrap();
    for (job, resume) in jobs.iter().zip(options) {
        let mut legacy = expected
            .jobs
            .iter()
            .find(|row| row.id == job.id)
            .unwrap()
            .clone();
        legacy.original_selection = None;
        assert_eq!(legacy.resume, resume);
        let typed = ended_exec_list::read(&read, &snapshot, &request, &job.id)
            .unwrap()
            .expect("ready without a payload read")
            .comparison_value()
            .unwrap();
        assert_eq!(typed, serde_json::to_value(legacy).unwrap(), "{}", job.id);
    }
}

#[test]
fn ended_exec_list_keyed_detail_still_reads_full_attempt_steps() {
    let fixture = Fixture::with_state(|_| {});
    let mut jobs = records(1, &template(&fixture));
    jobs[0]
        .attempt
        .as_mut()
        .unwrap()
        .steps
        .push(wrq_runner::Step {
            timestamp_ms: 1000,
            depth: 1,
            name: "step from the retained attempt".into(),
            status: "started".into(),
        });
    let db = ledger(&fixture);
    let tx = db.unchecked_transaction().unwrap();
    crate::store::save_ended_job(&tx, &jobs[0]).unwrap();
    tx.commit().unwrap();
    let (status, detail) = fixture.json("GET", &format!("/api/v1/jobs/{}", jobs[0].id), "");
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["steps"][0]["name"], "step from the retained attempt");
}

// Paths are JSON pointers. An entry allows exactly one reported field, not a prefix.
// Keep this empty until a change to the ended exec contract is approved.
const ALLOWED_DIFFERENCES: &[&str] = &[];

fn compare(path: &str, legacy: &Value, typed: &Value, differences: &mut BTreeSet<String>) {
    if legacy == typed {
        return;
    }
    match (legacy, typed) {
        (Value::Object(old), Value::Object(new)) => {
            for key in old.keys().chain(new.keys()).collect::<BTreeSet<_>>() {
                let key_path = format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"));
                match (old.get(key), new.get(key)) {
                    (Some(old), Some(new)) => compare(&key_path, old, new, differences),
                    _ => {
                        differences.insert(key_path);
                    }
                }
            }
        }
        (Value::Array(old), Value::Array(new)) if old.len() == new.len() => {
            for (index, (old, new)) in old.iter().zip(new).enumerate() {
                compare(&format!("{path}/{index}"), old, new, differences);
            }
        }
        _ => {
            differences.insert(path.to_owned());
        }
    }
}

#[test]
fn ended_exec_list_oracle_distinguishes_absence_null_and_array_order() {
    let old = serde_json::json!({"added/~":null,"samples":[{"cpu":1},{"cpu":2}]});
    let new = serde_json::json!({"samples":[{"cpu":2},{"cpu":1}]});
    let mut differences = BTreeSet::new();
    compare("", &old, &new, &mut differences);
    assert_eq!(
        differences,
        BTreeSet::from([
            "/added~1~0".to_owned(),
            "/samples/0/cpu".to_owned(),
            "/samples/1/cpu".to_owned(),
        ])
    );
}

fn exercise_projection_gaps(job: &mut Job) {
    job.meter.used_at_ms = 54_321;
    job.meter.noted_ms = 12_345;
    job.run = crate::history::RunTrack {
        id: "earlier-attempt".into(),
        started_ms: Some(123),
        paused_ms: 456,
        resumed_ms: Some(789),
        spec_hash: Some("spec-hash".into()),
        config_hash: Some("config-hash".into()),
    };
    job.checkpoint = Some(wrq_runner::Checkpoint {
        attempt: "saved-attempt".into(),
        recovery: wrq_runner::Recovery {
            cpus: 5,
            fingerprint: Some(91),
        },
    });
    job.checkpoint_bytes = Some(4_096);
    job.args = vec!["--fixture".into(), String::new()];
    job.tree = "/exact/./tree/".into();
    job.cpu_ids = vec![5, 1, 4];
    job.platforms = Some(vec!["linux/amd64".into(), "linux/arm64".into()]);
    job.forgejo.as_mut().unwrap().branch = Some("main".into());
    job.forgejo.as_mut().unwrap().branch_checked = true;
    job.resume = Some(crate::Resume {
        size: None,
        memory_mib: Some(64),
        timeout_secs: Some(30),
    });
    job.meter.waits.push(crate::meter::Wait {
        from_ms: 10,
        to_ms: 253_402_300_799_999,
        memory: true,
    });
    job.frozen = false;
    let attempt = job.attempt.as_mut().unwrap();
    attempt.frozen = !job.frozen;
    attempt.pause_requested = !job.pause_requested;
    attempt.runner_instance = Some("retained runner".into());
    attempt.oom_reason = Some("retained OOM reason".into());
    attempt.diagnostics = vec!["detail".into(), "another diagnostic".into()];
    attempt.overload_freeze = Some(wrq_runner::FreezeTime {
        total_ms: 5,
        ..wrq_runner::FreezeTime::default()
    });
    attempt.series.push(crate::model::ResourceSample {
        timestamp_ms: 50,
        cpu_millis: u64::MAX,
        memory: 4000,
        containers: std::collections::BTreeMap::from([(
            "db".into(),
            wrq_runner::ContainerMemory {
                current_mib: 7,
                ..Default::default()
            },
        )]),
    });
    attempt.steps.push(wrq_runner::Step {
        timestamp_ms: 1000,
        depth: 1,
        name: "payload step".into(),
        status: "started".into(),
    });
}

fn deny_payload_reads(read: &rusqlite::Connection) {
    read.authorizer(Some(|context: AuthContext<'_>| match context.action {
        AuthAction::Read {
            table_name: "ledger_job",
            ..
        } => Authorization::Deny,
        _ => Authorization::Allow,
    }))
    .unwrap();
    let error = read
        .prepare("SELECT record_id FROM ledger_job")
        .unwrap_err();
    assert!(error.to_string().contains("prohibited"), "{error}");
}

fn compare_quarter(first: u64) {
    assert!(
        ALLOWED_DIFFERENCES.is_empty(),
        "no ended exec differences have been approved"
    );
    let fixture = Fixture::with_state(|_| {});
    let mut jobs = records(1_750, &template(&fixture));
    exercise_projection_gaps(&mut jobs[0]);
    for (offset, job) in jobs.iter_mut().enumerate() {
        job.id = format!("history-{:05}", first + u64::try_from(offset).unwrap());
    }
    let db = ledger(&fixture);
    write_jobs(&db, &jobs);
    let snapshot = snapshot(&fixture, jobs.clone());
    let request = Request::new("ls");
    let reply = snapshot_ls(&snapshot, &request).unwrap();
    let read = ended_read::open(fixture.root.path()).unwrap();
    deny_payload_reads(&read);
    let mut differences = BTreeSet::new();
    let mut remaining = jobs
        .iter()
        .map(|job| job.id.as_str())
        .collect::<BTreeSet<_>>();
    for mut job in reply
        .jobs
        .into_iter()
        .filter(|job| job.phase == wrq_runner::Phase::Ended)
    {
        assert!(
            remaining.remove(job.id.as_str()),
            "unexpected or duplicate id {}",
            job.id
        );
        // Original selection is intentionally an active/paused field under both proposals.
        job.original_selection = None;
        let typed = ended_exec_list::read(&read, &snapshot, &request, &job.id)
            .unwrap()
            .unwrap();
        assert_eq!(typed.metered, job.meter.used_at_ms != 0);
        compare(
            "",
            &serde_json::to_value(&job).unwrap(),
            &typed.comparison_value().unwrap(),
            &mut differences,
        );
    }
    assert!(remaining.is_empty(), "missing seeded ids: {remaining:?}");
    let unapproved = differences
        .iter()
        .filter(|path| !ALLOWED_DIFFERENCES.contains(&path.as_str()))
        .map(String::as_str)
        .collect::<Vec<_>>();
    eprintln!("Ended exec parity quarter {first}: unapproved field differences: {unapproved:?}");
    assert!(
        unapproved.is_empty(),
        "unapproved differences: {unapproved:?}"
    );
}

#[test]
fn ended_exec_list_oracle_first_quarter() {
    compare_quarter(0);
}
#[test]
fn ended_exec_list_oracle_second_quarter() {
    compare_quarter(1_750);
}
#[test]
fn ended_exec_list_oracle_third_quarter() {
    compare_quarter(3_500);
}
#[test]
fn ended_exec_list_oracle_fourth_quarter() {
    compare_quarter(5_250);
}
