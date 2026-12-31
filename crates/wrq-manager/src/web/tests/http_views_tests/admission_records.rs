#[test]
fn http_capped_container_job_shows_the_cap_in_words() {
    for shared in [false, true] {
        let fixture = Fixture::with_state(|coordinator| {
            let general = if shared { "[1,2]" } else { "[]" };
            let config = wrq_core::HostConfig::parse(&format!("exclusive_container_memory_cap_mib=65536\n[cpus]\ntla=[0]\ngeneral={general}\n[memory]\ntotal='65GiB'\nreserve='1GiB'\n[container]\nmemory_cap='8GiB'\nmay_borrow_tla=true\nborrow_tla_max_cpus=1")).unwrap();
            coordinator.state.ledger.reload(config);
            let job = coordinator.state.jobs.get_mut("job-1").unwrap();
            if !shared {
                assert!(coordinator
                    .state
                    .ledger
                    .withdraw(&wrq_core::JobId::new("job-1")));
                coordinator
                    .state
                    .ledger
                    .submit(wrq_core::JobRequest {
                        id: wrq_core::JobId::new("job-1"),
                        kind: wrq_core::JobKind::Container,
                        priority: None,
                        cpus: Some(1),
                        memory_mib: Some(96 * 1024),
                        size: None,
                    })
                    .unwrap();
            }
            job.job_file = job.job_file.replace("128MiB", "96GiB");
        });
        let (status, job) = fixture.get("/api/v1/jobs/job-1");
        assert_eq!(status, 200);
        let (quota, note) = if shared {
            (8.0, "declared 96 GiB, capped to 8 GiB (container cap)")
        } else {
            (
                64.0,
                "declared 96 GiB, capped to 64 GiB (exclusive-CPU cap)",
            )
        };
        assert_eq!(job["mem_gib"], quota);
        assert_eq!(job["memory_note"], note);
        let (_, jobs) = fixture.get("/api/v1/jobs");
        assert_eq!(jobs[0]["memory_note"], note);
    }
}

#[test]
fn http_jobs_show_the_tmpfs_total_before_and_after_admission() {
    for (pooled, admitted, observed) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, true, true),
    ] {
        let fixture = Fixture::with_state(|coordinator| {
            coordinator.state.ledger.reload(big_config(70, "2h"));
            if pooled {
                coordinator.state.pool = Some(crate::pool_config_tests::pool(&["linux/amd64"]));
            }
            let submission = crate::fixtures::container_submission_with_compose(
                "tmpfs",
                "services:\n  job:\n    depends_on: [db]\n    tmpfs: ['/target:size=256m']\n  db:\n    tmpfs: ['/data:size=1g']\n",
            ).unwrap();
            coordinator.submit(&submission, 0).unwrap();
            if admitted {
                coordinator
                    .state
                    .ledger
                    .withdraw(&wrq_core::JobId::new("job-1"));
                admit_all(coordinator);
            }
            if observed {
                let mut attempt = crate::level_facts_tests::attempt_after("tmpfs", 0, &[]);
                attempt.memory_limit = 1408 << 20;
                coordinator.state.jobs.get_mut("tmpfs").unwrap().attempt = Some((&attempt).into());
            }
            let job = &coordinator.state.jobs["tmpfs"];
            let view = crate::http_views::job(&coordinator.state, job, "fixture", false).unwrap();
            assert_eq!(view["mem_gib"], 1.375, "direct view, admitted={admitted}");
        });
        let (status, job) = fixture.get("/api/v1/jobs/tmpfs");
        assert_eq!(status, 200);
        assert_eq!(job["mem_gib"], 1.375, "compact detail, admitted={admitted}");
        let (status, jobs) = fixture.get("/api/v1/jobs");
        assert_eq!(status, 200);
        let job = jobs
            .as_array()
            .unwrap()
            .iter()
            .find(|job| job["id"] == "tmpfs")
            .unwrap();
        assert_eq!(job["mem_gib"], 1.375, "compact list, admitted={admitted}");
    }
}

#[test]
fn http_detail_carries_why_the_containers_together_passed_the_memory_quota() {
    let reason = "the job passed its memory quota of 8 GiB (largest: `db`, 5 GiB)";
    let fixture = Fixture::with_state(|coordinator| {
        let job = coordinator.state.jobs.get_mut("job-1").unwrap();
        job.attempt = Some(
            serde_json::from_value(json!({
                "host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(1000).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0,
                "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
                "last_output_at":"1970-01-01T00:00:01.000Z","steps":[],"diagnostics":[], "oom_reason":reason
            }))
            .unwrap(),
        );
    });
    assert_eq!(fixture.get("/api/v1/jobs/job-1").1["oom_reason"], reason);
    let plain = Fixture::with_state(|_| {});
    assert_eq!(plain.get("/api/v1/jobs/job-1").1["oom_reason"], Value::Null);
}

#[test]
fn http_container_job_within_the_cap_has_no_note() {
    let fixture = Fixture::with_state(|_| {});
    let (_, job) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(job["mem_gib"], 0.125);
    assert_eq!(job["memory_note"], Value::Null);
}

fn big_config(memory_gib: u32, time_cap: &str) -> wrq_core::HostConfig {
    wrq_core::HostConfig::parse(&format!("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='128GiB'\nreserve='8GiB'\n[sizes.big]\ncpus=4\nmemory='{memory_gib}GiB'\ntime_cap='{time_cap}'\n[tla]\ntlx_rev='abc'")).unwrap()
}

/// Admit every waiting job the way the tick does: it holds the CPUs and memory the ledger gave it.
fn admit_all(coordinator: &mut crate::Manager<crate::SqliteStore>) {
    for admission in coordinator.state.ledger.admit_all() {
        let job = coordinator
            .state
            .jobs
            .get_mut(&admission.id.to_string())
            .unwrap();
        job.phase = wrq_runner::Phase::Running;
        let size = job
            .size
            .map(|size| coordinator.state.ledger.config().size(size));
        job.record_admission(
            &admission,
            size.map(|size| size.time_cap_secs),
            size.and_then(|size| size.disk_cap_mib),
        );
    }
}

/// A big model check submitted while big is 80 GiB with a 3 h cap; `wrq reload` then lowers big to
/// 70 GiB and 2 h. With `admit` the check was admitted before the reload, and the container job
/// `job-1` with it. `configure` then changes the state, given the check's id.
fn big_check_after_a_reload(
    admit: bool,
    configure: impl FnOnce(&mut crate::Manager<crate::SqliteStore>, &str),
) -> (Fixture, String) {
    let mut submission = crate::manager_tests::tla_submission();
    submission.tla.as_mut().unwrap().size = Some(wrq_core::Size::Big);
    let id = submission.id.clone();
    let check = id.clone();
    let fixture = Fixture::with_state(move |coordinator| {
        coordinator.state.ledger.reload(big_config(80, "3h"));
        let mut request = crate::Request::new("submit");
        request.submission = Some(submission);
        coordinator.handle(&request, 0).unwrap();
        if admit {
            admit_all(coordinator);
        }
        coordinator.state.ledger.reload(big_config(70, "2h"));
        configure(coordinator, &check);
    });
    (fixture, id)
}

fn with_attempt(job: &mut crate::Job) {
    job.attempt = Some(
        serde_json::from_value(json!({
            "host":"fixture", "started_at":wrq_core::UnixMillis::from_millis(1000).to_utc_text().unwrap(), "ended_at":null, "memory_limit":0,
            "usage":{"cpu_millis":0,"peak_cpu_millis":0,"memory":0,"peak_memory":0},
            "last_output_at":"1970-01-01T00:00:01.000Z","steps":[],"diagnostics":[]
        }))
        .unwrap(),
    );
}

// r[verify api.model-size]
#[test]
fn a_running_check_shows_the_values_it_was_admitted_with_after_its_size_is_lowered() {
    let (fixture, id) = big_check_after_a_reload(true, |_, _| {});
    let (status, job) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(status, 200, "{job}");
    assert_eq!(job["size"], "big");
    assert_eq!(job["cpus"], 4);
    assert_eq!(job["mem_gib"], 80.0);
    assert_eq!(job["cap_s"], 3 * 3600);
    assert_eq!(job["tla"]["cap_s"], 3 * 3600);
    assert_eq!(job["memory_note"], Value::Null);
    let (_, jobs) = fixture.get("/api/v1/jobs");
    let listed = jobs.as_array().unwrap().iter().find(|job| job["id"] == id);
    assert_eq!(listed.unwrap()["mem_gib"], 80.0);
}

#[test]
fn a_check_shows_the_enforced_cap_when_it_differs_from_its_size() {
    for (timeout, expected, paused) in [
        ("1h", json!(3600), false),
        ("1h", json!(3600), true),
        ("5m", Value::Null, true),
    ] {
        let mut submission = crate::manager_tests::quint_submission();
        submission
            .job_file
            .push_str(&format!("\ntimeout='{timeout}'"));
        submission.tla.as_mut().unwrap().size = Some(wrq_core::Size::Big);
        let id = submission.id.clone();
        let fixture = Fixture::with_state(move |coordinator| {
            coordinator.state.ledger.reload(big_config(80, "5m"));
            let mut request = crate::Request::new("submit");
            request.submission = Some(submission.clone());
            coordinator.handle(&request, 0).unwrap();
            admit_all(coordinator);
            let admission = coordinator
                .state
                .ledger
                .running()
                .iter()
                .find(|a| a.id.to_string() == submission.id)
                .unwrap();
            let file = wrq_core::JobFile::parse(&submission.job_file).unwrap();
            let expansion = wrq_runner::expand_quint(
                &submission.name,
                file.quint(&submission.name).unwrap().unwrap(),
                submission.tla.as_ref().unwrap(),
                admission,
                coordinator.state.ledger.config().size(wrq_core::Size::Big),
            )
            .unwrap();
            let mut attempt = crate::level_facts_tests::attempt_after(&submission.id, 0, &[]);
            attempt.timeout_ms = expansion.exec.cap_secs * 1000;
            coordinator
                .observed(&submission.id, Ok(attempt), false)
                .unwrap();
            if paused {
                let job = coordinator.state.jobs.get_mut(&submission.id).unwrap();
                job.phase = wrq_runner::Phase::Paused;
                job.outcome = Some(wrq_runner::Outcome::Paused(wrq_runner::Pause::new(
                    wrq_runner::PauseKind::Cap,
                    "cap",
                )));
            }
        });
        let (_, detail) = fixture.get(&format!("/api/v1/jobs/{id}"));
        assert_eq!(detail["cap_s"], 300);
        assert_eq!(detail["enforced_cap_s"], expected);
        let cap = if timeout == "1h" { 3600 } else { 300 };
        assert_eq!(detail["tla"]["cap_s"], cap);
        if paused {
            assert_eq!(detail["pause"]["tla"]["cap_s"], cap);
        }
        let (_, jobs) = fixture.get("/api/v1/jobs");
        let job = jobs
            .as_array()
            .unwrap()
            .iter()
            .find(|job| job["id"] == id)
            .unwrap();
        assert_eq!(job["cap_s"], 300);
        assert_eq!(job["enforced_cap_s"], expected);
        if paused {
            assert_eq!(job["pause"]["tla"]["cap_s"], cap);
        }
        let mut old = job.clone();
        old.as_object_mut().unwrap().remove("enforced_cap_s");
        let _: crate::http_views::CommonListRecord = serde_json::from_value(old).unwrap();
    }
}

// r[verify api.model-size]
#[test]
fn a_queued_check_shows_the_current_size_marked_if_started_now() {
    let (fixture, id) = big_check_after_a_reload(false, |_, _| {});
    let (_, job) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(job["state"], "queued");
    assert_eq!(job["cpus"], 4);
    assert_eq!(job["mem_gib"], 70.0);
    assert_eq!(job["cap_s"], 2 * 3600);
    assert_eq!(job["memory_note"], "if started now");
}

#[test]
fn a_record_without_admitted_values_falls_back_to_the_config_and_says_so() {
    let (fixture, id) = big_check_after_a_reload(true, |coordinator, id| {
        let job = coordinator.state.jobs.get_mut(id).unwrap();
        job.admitted = None;
        with_attempt(job);
    });
    let (_, job) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(job["state"], "running");
    assert_eq!(job["mem_gib"], 70.0);
    assert_eq!(job["cap_s"], 2 * 3600);
    assert_eq!(
        job["memory_note"],
        "not recorded at admission; shown from the current config"
    );
}

#[test]
fn the_history_and_stats_rows_show_the_admitted_value() {
    let (fixture, id) = big_check_after_a_reload(true, |coordinator, id| {
        let job = coordinator.state.jobs.get_mut(id).unwrap();
        with_attempt(job);
        job.phase = wrq_runner::Phase::Ended;
        job.outcome = Some(wrq_runner::Outcome::Passed);
        job.ended_ms = Some(5000);
        let job = &coordinator.state.jobs[id];
        let finished = crate::stats::Finished::of(&coordinator.state, job, "fixture")
            .unwrap()
            .unwrap();
        assert!((finished.declared_gib - 80.0).abs() < 1e-9);
        assert_eq!(finished.cpus, 4);
        assert_eq!(finished.cap_s, Some(3 * 3600));
    });
    let (_, history) = fixture.get("/api/v1/history?kind=tla");
    let row = &history["jobs"][0];
    assert_eq!(row["id"], id);
    assert_eq!(row["mem_gib"], 80.0);
    assert_eq!(row["cap_s"], 3 * 3600);
}

#[test]
fn the_shown_memory_of_the_running_jobs_and_the_free_memory_add_up_after_a_size_is_lowered() {
    let (fixture, _) = big_check_after_a_reload(true, |coordinator, _| {
        let host = crate::http_views::host(&coordinator.state.host_view_input(), "fixture");
        assert_eq!(host["running"].as_array().unwrap().len(), 2, "{host}");
    });
    let (_, jobs) = fixture.get("/api/v1/jobs");
    let shown: f64 = jobs
        .as_array()
        .unwrap()
        .iter()
        .filter(|job| job["state"] == "running")
        .map(|job| job["mem_gib"].as_f64().unwrap())
        .sum();
    let (_, hosts) = fixture.get("/api/v1/hosts");
    let free = hosts[0]["free_memory_mib"].as_f64().unwrap() / 1024.0;
    // 128 GiB less the 8 GiB reserve is usable, whatever the sizes are now.
    assert!((shown + free - 120.0).abs() < 1e-6, "{shown} + {free}");
}

/// TLC recovers only with the threads that wrote its checkpoint: the page shows the engine's
/// workers against the CPUs the job holds, so a resumed job running fewer workers than CPUs shows.
// r[verify api.model-size]
#[test]
fn a_model_check_shows_its_workers_against_its_cpus() {
    const TLC: &str = "[jobs.model]\nkind='tla'\nspec='Spec'\nengine='tlc'\ncfgs=['Spec.cfg']";
    let checkpoint = |cpus| wrq_runner::Checkpoint {
        attempt: "a".into(),
        recovery: wrq_runner::Recovery {
            cpus,
            fingerprint: Some(55),
        },
    };
    // Running on 4 CPUs from a checkpoint a 2-thread run wrote, before the ledger held its CPUs.
    let (fixture, id) = big_check_after_a_reload(true, |coordinator, id| {
        let job = coordinator.state.jobs.get_mut(id).unwrap();
        job.job_file = TLC.into();
        job.checkpoint = Some(checkpoint(2));
    });
    let (_, job) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(
        (job["workers"].clone(), job["cpus"].clone()),
        (json!(2), json!(4))
    );
    assert_eq!(job["checkpoint_workers"], 2);
    // Queued again by a resume: it waits for the checkpoint's CPUs, not big's.
    let (fixture, id) = big_check_after_a_reload(false, |coordinator, id| {
        let job = coordinator.state.jobs.get_mut(id).unwrap();
        job.job_file = TLC.into();
        job.checkpoint = Some(checkpoint(2));
        job.resume = Some(crate::Resume::default());
    });
    let (_, job) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(job["state"], "queued");
    assert_eq!(
        (job["workers"].clone(), job["cpus"].clone()),
        (json!(2), json!(2))
    );
    // tlx takes any thread count: a resumed tlx run has one worker per CPU it holds.
    let (fixture, id) = big_check_after_a_reload(true, |coordinator, id| {
        coordinator.state.jobs.get_mut(id).unwrap().checkpoint = Some(checkpoint(2));
    });
    let (_, job) = fixture.get(&format!("/api/v1/jobs/{id}"));
    assert_eq!(
        (job["workers"].clone(), job["cpus"].clone()),
        (json!(4), json!(4))
    );
    assert_eq!(job["checkpoint_workers"], Value::Null);
    // A container job has no engine, so no workers.
    let (_, job) = fixture.get("/api/v1/jobs/job-1");
    assert_eq!(job.get("workers"), None);
}

#[test]
fn http_tla_detail_names_the_run_and_carries_level_size_memory_and_disk() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        crate::progress_tests::running_tla(coordinator);
        let id = crate::manager_tests::tla_submission().id;
        let job = coordinator.state.jobs.get_mut(&id).unwrap();
        let attempt = job.attempt.as_mut().unwrap();
        attempt.level_series[1].resources.memory_current = Some(2 << 30);
        attempt.level_series[1].resources.disk_bytes = 3 << 30;
        attempt.level_series[2].resources.memory_peak = Some(1 << 30);
    });
    let id = crate::manager_tests::tla_submission().id;
    let tla = &fixture.get(&format!("/api/v1/jobs/{id}")).1["tla"];
    // [running_s, depth, generated, distinct, queue, size, memory GiB or null, disk GiB].
    assert_eq!(
        tla["levels"][1],
        json!([40, 2, 9_600_000, 2_400_000, 900_000, 1_000_000, 2.0, 3.0])
    );
    assert_eq!(tla["levels"][2][6], 1.0); // no current memory: the peak
    assert_eq!(tla["levels"][0][6], Value::Null);
    let run = &tla["run"];
    assert_eq!(run["configuration"], "Spec.cfg");
    assert!(run["id"].as_str().is_some_and(|id| !id.is_empty()));
    assert!(run["spec_hash"].is_string() && run["config_hash"].is_string());
}

// r[verify api.model-comparison]
#[test]
fn http_comparison_route_compares_a_running_job_with_its_earlier_runs() {
    let fixture = Fixture::with_state(|coordinator| {
        coordinator.state.ledger.reload(wrq_core::HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[4]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap());
        let (_, template) = crate::progress_runs_tests::running(coordinator);
        let series = crate::progress_runs_tests::levels(20, 10_000);
        crate::progress_runs_tests::record(coordinator, &template, "old", 100, 200_000, &series);
    });
    let id = crate::manager_tests::tla_submission().id;
    let (status, answer) = fixture.get(&format!("/api/v1/jobs/{id}/comparison"));
    assert_eq!(status, 200);
    let comparison = &answer["comparison"];
    assert_eq!(comparison["depth"], 12);
    assert_eq!(comparison["previous"]["running_ms"], 120_000);
    assert_eq!(comparison["previous"]["percent"], 100);
    assert_eq!(comparison["estimate"]["state"], "eta");
    assert_eq!(comparison["estimate"]["runs"], 1);
    assert_eq!(
        answer["text"],
        "level 12, 4m00s (prev 2m00s, +100%), est 3m from 1 run"
    );
    // Any other job, and an unknown one, have none.
    assert_eq!(
        fixture.get("/api/v1/jobs/job-1/comparison").1,
        json!({"comparison": null, "text": null})
    );
    assert_eq!(fixture.get("/api/v1/jobs/nope/comparison").0, 404);
}
