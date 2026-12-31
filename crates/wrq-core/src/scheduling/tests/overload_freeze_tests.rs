use crate::{overload_action, HostConfig, JobId, OverloadAction, OverloadJob, OverloadThresholds};

fn job(id: &str, priority: i32, started_ms: u64, measured_millis: u64) -> OverloadJob {
    OverloadJob {
        id: JobId::new(id),
        priority,
        started_ms,
        measured_millis,
        never_freeze: false,
    }
}

// r[verify sched.load-freeze]
#[test]
fn overload_freeze_orders_eligible_victims() {
    let limits = OverloadThresholds::default();
    let high = job("high", 2, 4, 2000);
    let old = job("old", 1, 1, 2000);
    let new = job("new", 1, 2, 2000);
    let ci = OverloadJob {
        never_freeze: true,
        ..job("ci", 0, 3, 2000)
    };
    let expected = Some(OverloadAction::Freeze(new.id.clone()));
    let mut running = [ci, high, old, new];
    assert_eq!(
        overload_action(&limits, 4000, 3800, &running, &[]),
        expected
    );
    assert_eq!(overload_action(&limits, 4000, 3799, &running, &[]), None);
    assert_eq!(
        overload_action(&limits, 4000, 4000, &running[..3], &[]),
        None
    );
    assert_eq!(
        overload_action(&limits, 1000, 1000, &running[..1], &[]),
        Some(OverloadAction::NoCandidate)
    );
    running[1].measured_millis = 2001;
    assert_eq!(
        overload_action(&limits, 4000, 4000, &running[..3], &[]),
        Some(OverloadAction::Freeze(running[2].id.clone()))
    );
}

#[test]
fn overload_freeze_orders_full_range_timestamps_then_job_ids() {
    let running = [
        job("a-old", 1, 0, 2500),
        job("z-new", 1, u64::MAX, 2500),
        job("b-new", 1, u64::MAX, 2500),
    ];
    assert_eq!(
        overload_action(&OverloadThresholds::default(), 4000, 4000, &running, &[]),
        Some(OverloadAction::Freeze(JobId::new("b-new")))
    );
}

// r[verify sched.load-freeze]
#[test]
fn overload_freeze_thaws_only_the_last_job_and_only_with_room_for_it() {
    let limits = OverloadThresholds::default();
    let frozen = [job("first", 1, 1, 500), job("last", 1, 2, 2000)];
    let mut running = [job("running", 3, 3, 2801)];
    assert_eq!(
        overload_action(&limits, 4000, 4000, &running, &frozen),
        None
    );
    running[0].measured_millis = 2800;
    // Live CPU still at 100% (>= live_percent) holds the thaw even though measured demand dropped.
    assert_eq!(
        overload_action(&limits, 4000, 4000, &running, &frozen),
        None
    );
    assert_eq!(
        overload_action(&limits, 4000, 3000, &running, &frozen),
        Some(OverloadAction::Unfreeze(frozen[1].id.clone()))
    );
    assert_eq!(overload_action(&limits, 0, 0, &[], &frozen), None);
}

// r[verify sched.overload-thaw]
#[test]
fn overload_freeze_skips_a_reclaimed_job_that_cannot_thaw_alone() {
    let limits = OverloadThresholds::default();
    let reclaimed = job("reclaimed", 0, 1, 7000);
    assert_eq!(
        overload_action(&limits, 4000, 4000, std::slice::from_ref(&reclaimed), &[]),
        None
    );
    let ordinary = job("ordinary", 1, 2, 4800);
    let expected = OverloadAction::Freeze(ordinary.id.clone());
    assert_eq!(
        overload_action(&limits, 4000, 4000, &[reclaimed, ordinary], &[]),
        Some(expected)
    );
}

// r[verify sched.overload-thaw]
#[test]
fn overload_freeze_releases_an_oversized_job_when_it_is_alone() {
    let limits = OverloadThresholds::default();
    let frozen = [job("oversized after reload", 1, 100, 5000)];
    assert_eq!(
        overload_action(&limits, 4000, 0, &[], &frozen),
        Some(OverloadAction::Unfreeze(frozen[0].id.clone()))
    );
    assert_eq!(
        overload_action(&limits, 4000, 0, &[job("running", 1, 200, 1000)], &frozen),
        None
    );
}

#[test]
fn overload_freeze_thresholds_default_and_validate() {
    let base = "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n";
    let config = HostConfig::parse(base).unwrap();
    assert!(!config.freeze_on_overload);
    assert_eq!(
        config.overload_freeze,
        OverloadThresholds {
            window: std::time::Duration::from_secs(30),
            live_percent: 95,
            freeze_percent: 150,
            unfreeze_percent: 120
        }
    );
    let mut snapshot = toml::Value::try_from(config).unwrap();
    snapshot.as_table_mut().unwrap().remove("overload_freeze");
    assert_eq!(
        snapshot.try_into::<HostConfig>().unwrap().overload_freeze,
        OverloadThresholds::default()
    );
    let limits = "[overload_freeze]\nwindow='20s'\nlive_percent=90\nfreeze_percent=140\nunfreeze_percent=110\n";
    let config = HostConfig::parse(&format!("{base}{limits}")).unwrap();
    assert_eq!(
        config.overload_freeze,
        OverloadThresholds {
            window: std::time::Duration::from_secs(20),
            live_percent: 90,
            freeze_percent: 140,
            unfreeze_percent: 110
        }
    );
    for invalid in [
        "window='0s'",
        "live_percent=0",
        "live_percent=101",
        "unfreeze_percent=0",
        "unfreeze_percent=150",
        "freeze_percent=119",
    ] {
        let reason = HostConfig::parse(&format!("{base}[overload_freeze]\n{invalid}\n"))
            .unwrap_err()
            .to_string();
        assert!(reason.contains("overload_freeze"), "{reason}");
    }
}
