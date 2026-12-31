use crate::cpu_profile::{profile_fits, ramp_duration, ProfileDemand};
use crate::HostConfig;
use std::time::Duration;

// r[verify sched.profile-fit]
#[test]
fn profile_fit_checks_elapsed_bursts_live_and_missing_history() {
    let running = ProfileDemand {
        profile: Some(&[Some(4000), Some(500), Some(500)]),
        declared: 4000,
        elapsed_secs: 10,
        live: 500,
    };
    let newcomer = ProfileDemand {
        profile: Some(&[Some(4000), Some(500)]),
        declared: 4000,
        elapsed_secs: 0,
        live: 0,
    };
    assert!(profile_fits(&[running], &newcomer, 20, 5000));
    let burst = ProfileDemand {
        elapsed_secs: 0,
        ..running
    };
    assert!(!profile_fits(&[burst], &newcomer, 20, 5000));
    let no_history = ProfileDemand {
        profile: None,
        ..running
    };
    assert!(!profile_fits(&[no_history], &newcomer, 20, 5000));
    let live = ProfileDemand {
        live: 2000,
        ..running
    };
    assert!(!profile_fits(&[live], &newcomer, 20, 5000));
    let future = ProfileDemand {
        profile: Some(&[Some(0), Some(4000)]),
        ..newcomer
    };
    assert!(!profile_fits(&[burst], &future, 10, 4000));
    assert!(profile_fits(&[], &newcomer, 0, 4000));
    let past_end = ProfileDemand {
        elapsed_secs: 1000,
        ..running
    };
    assert!(profile_fits(&[past_end], &newcomer, 20, 5000));
    let empty = ProfileDemand {
        profile: Some(&[]),
        ..running
    };
    assert!(!profile_fits(&[empty], &newcomer, 20, 5000));
}

// r[verify sched.profile-fit]
#[test]
fn profile_horizon_and_elapsed_use_whole_buckets() {
    let newcomer = ProfileDemand {
        profile: Some(&[Some(0), Some(4_000), Some(0)]),
        declared: 4_000,
        elapsed_secs: 0,
        live: 0,
    };
    assert!(profile_fits(&[], &newcomer, 9, 3_999));
    assert!(!profile_fits(&[], &newcomer, 10, 3_999));
    let running = ProfileDemand {
        elapsed_secs: 9,
        ..newcomer
    };
    assert!(profile_fits(&[running], &newcomer, 0, 3_999));
    assert!(!profile_fits(&[running], &newcomer, 10, 3_999));
    let far_past = ProfileDemand {
        elapsed_secs: u64::MAX,
        ..newcomer
    };
    assert!(profile_fits(&[far_past], &far_past, 10, 0));
}

// r[verify sched.ramp]
#[test]
fn ramp_only_finishes_after_two_complete_quiet_buckets() {
    let profile = [Some(9_000), Some(2_000), Some(2_000), Some(2_000)];
    for (cap, expected) in [(29_999, 29_999), (30_000, 30_000), (35_000, 30_000)] {
        assert_eq!(
            ramp_duration(&profile, Duration::from_millis(cap)),
            Duration::from_millis(expected)
        );
    }
    let cap = Duration::from_secs(15);
    assert_eq!(ramp_duration(&[None, None], cap), cap);
}

#[test]
fn profile_settings_default_validate_and_parse() {
    let base = "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n";
    let default = HostConfig::parse(base).unwrap();
    assert!(!default.admit_by_history.cpu_profile);
    assert_eq!(default.admit_by_history.cpu_profile_horizon.as_secs(), 600);
    let valid = HostConfig::parse(&format!(
        "{base}[admit_by_history]\ncpu=true\ncpu_profile=true\ncpu_profile_horizon='25s'\n"
    ))
    .unwrap();
    assert!(valid.admit_by_history.cpu_profile);
    assert_eq!(valid.admit_by_history.cpu_profile_horizon.as_secs(), 25);
    let error =
        HostConfig::parse(&format!("{base}[admit_by_history]\ncpu_profile=true\n")).unwrap_err();
    assert!(error.to_string().contains("cpu_profile"));
    assert!(error.to_string().contains("cpu"));
    assert!(HostConfig::parse(&format!(
        "{base}[admit_by_history]\ncpu_profile_horizon='0s'\n"
    ))
    .is_err());
}
