// Storage and build tests; included in the original test module.

#[test]
fn aging_reservation_durations_must_be_positive_and_use_duration_units() {
    for invalid in [
        "reserve_after='0s'",
        "reserve_max='bad'",
        "reserve_max='18446744073709551615s'",
    ] {
        let error = HostConfig::parse(&format!("{CFG}\n[admission]\n{invalid}\n")).unwrap_err();
        let field = invalid.split_once('=').unwrap().0;
        assert!(error.to_string().contains(field), "{error}");
    }
}

// r[verify jobs.image-quota]
#[test]
fn image_build_quota_defaults_and_overrides() {
    let base = "[cpus]\ngeneral=[0]\ntla=[]\n[memory]\ntotal='16GiB'\nreserve='1GiB'\n";
    let build = |extra: &str| crate::HostConfig::parse(&format!("{base}{extra}"));
    assert_eq!(
        build("").unwrap().build,
        crate::BuildQuota {
            cpus: 4,
            memory_mib: 8192
        }
    );
    assert_eq!(
        build("[build]\ncpus=2\nmemory='3GiB'\n").unwrap().build,
        crate::BuildQuota {
            cpus: 2,
            memory_mib: 3072
        }
    );
    for invalid in ["cpus=0", "memory='0MiB'", "time_cap='1m'", "memory='bad'"] {
        build(&format!("[build]\n{invalid}\n")).unwrap_err();
    }
}

#[test]
fn a_scratch_dir_is_parsed_and_must_be_absolute() {
    let config = HostConfig::parse(&format!(
        "{CFG}\n[storage]\nscratch_dir = '/srv/ci/scratch'\n"
    ))
    .unwrap();
    assert_eq!(
        config.storage.scratch_dir.as_deref(),
        Some(std::path::Path::new("/srv/ci/scratch"))
    );
    let error =
        HostConfig::parse(&format!("{CFG}\n[storage]\nscratch_dir = 'relative'\n")).unwrap_err();
    assert!(error.to_string().contains("storage.scratch_dir"));
}

#[test]
fn log_directory_defaults_and_accepts_only_absolute_host_paths() {
    let logs =
        |s| serde_json::to_value(HostConfig::parse(s).unwrap()).unwrap()["logs"]["dir"].clone();
    assert_eq!(logs(CFG), "/dev/shm/wrq");
    assert_eq!(
        logs(&format!("{CFG}\n[logs]\ndir = '/var/log-tmpfs/wrq'\n")),
        "/var/log-tmpfs/wrq"
    );
    assert!(
        HostConfig::parse(&format!("{CFG}\n[logs]\ndir = 'relative'\n"))
            .unwrap_err()
            .to_string()
            .contains("logs.dir")
    );
}

#[test]
fn a_host_without_scratch_dir_is_unchanged() {
    assert_eq!(HostConfig::parse(CFG).unwrap().storage.scratch_dir, None);
}
use crate::job::{JobKind, Side, Size};

fn example_toml() -> &'static str {
    include_str!("../../../../../../examples/mgr-host/host.toml")
}

const CFG: &str = r#"
[cpus]
tla = [16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31]
general = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]

[memory]
total = "125GiB"
reserve = "5GiB"
"#;
