// Retention and caps tests; included in the original test module.

#[test]
fn contact_times_default_to_30_seconds_2_minutes_and_10_minutes() {
    let contact = HostConfig::parse(CFG).unwrap().contact;
    assert_eq!(
        (
            contact.silent_after.as_secs(),
            contact.down_after.as_secs(),
            contact.lost_grace.as_secs()
        ),
        (30, 120, 600)
    );
    let example = HostConfig::parse(example_toml()).unwrap();
    assert_eq!(example.contact, contact);
}

#[test]
fn a_contact_table_overrides_only_the_times_it_names() {
    let config = HostConfig::parse(&format!("{CFG}\n[contact]\ndown_after = \"5m\"\n")).unwrap();
    assert_eq!(config.contact.silent_after.as_secs(), 30);
    assert_eq!(config.contact.down_after.as_secs(), 300);
    assert_eq!(config.contact.lost_grace.as_secs(), 600);
    let config = HostConfig::parse(&format!(
        "{CFG}\n[contact]\nsilent_after = \"10s\"\nlost_grace = \"1h\"\n"
    ))
    .unwrap();
    assert_eq!(config.contact.silent_after.as_secs(), 10);
    assert_eq!(config.contact.lost_grace.as_secs(), 3600);
}

#[test]
fn a_bad_contact_time_names_its_key() {
    let error = refused(&format!("{CFG}\n[contact]\nsilent_after = \"0s\"\n"));
    assert_eq!(
        error.to_string(),
        "host config `contact.silent_after` must be above zero"
    );
    assert!(refused(&format!("{CFG}\n[contact]\ndown_after = \"0m\"\n"))
        .to_string()
        .contains("`contact.down_after`"));
    assert!(refused(&format!("{CFG}\n[contact]\nlost_grace = \"0h\"\n"))
        .to_string()
        .contains("`contact.lost_grace`"));
    let error = refused(&format!("{CFG}\n[contact]\nlost_grace = \"soon\"\n"));
    assert!(error.to_string().contains("`contact.lost_grace`"));
    assert!(matches!(
        refused(&format!("{CFG}\n[contact]\nsilent = \"1s\"\n")),
        ConfigError::Toml(_)
    ));
}

#[test]
fn a_snapshot_saved_before_the_contact_times_gets_the_defaults() {
    let mut old = toml::Value::try_from(HostConfig::parse(CFG).unwrap()).unwrap();
    old.as_table_mut().unwrap().remove("contact");
    let config = old.try_into::<HostConfig>().unwrap();
    assert_eq!(config.contact, HostConfig::parse(CFG).unwrap().contact);
}

#[test]
fn history_limits_default_to_fifty_runs_and_one_gibibyte() {
    let history = HostConfig::parse(CFG).unwrap().history;
    assert_eq!((history.keep_runs, history.max_disk_mib), (50, 1024));
    assert_eq!(history.max_bytes(), 1 << 30);
    let example = HostConfig::parse(example_toml()).unwrap();
    assert_eq!(example.history, history);
}

#[test]
fn a_history_table_overrides_only_the_limits_it_names() {
    let config = HostConfig::parse(&format!("{CFG}\n[history]\nkeep_runs = 5\n")).unwrap();
    assert_eq!(
        (config.history.keep_runs, config.history.max_disk_mib),
        (5, 1024)
    );
    let config = HostConfig::parse(&format!("{CFG}\n[history]\nmax_disk = \"256MiB\"\n")).unwrap();
    assert_eq!(
        (config.history.keep_runs, config.history.max_disk_mib),
        (50, 256)
    );
}

#[test]
fn a_bad_history_limit_names_its_key() {
    assert_eq!(
        refused(&format!("{CFG}\n[history]\nkeep_runs = 0\n")).to_string(),
        "host config `history.keep_runs` must be above zero"
    );
    assert!(refused(&format!("{CFG}\n[history]\nmax_disk = \"0MiB\"\n"))
        .to_string()
        .contains("`history.max_disk`"));
    assert!(refused(&format!("{CFG}\n[history]\nmax_disk = \"lots\"\n"))
        .to_string()
        .contains("`history.max_disk`"));
}

#[test]
fn a_snapshot_saved_before_the_history_limits_gets_the_defaults() {
    let mut old = toml::Value::try_from(HostConfig::parse(CFG).unwrap()).unwrap();
    old.as_table_mut().unwrap().remove("history");
    let config = old.try_into::<HostConfig>().unwrap();
    assert_eq!(config.history, HostConfig::parse(CFG).unwrap().history);
}

#[test]
fn disk_write_device_and_warning_default_and_validate() {
    let base = "[cpus]\ngeneral=[0]\ntla=[]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n";
    let default = HostConfig::parse(base).unwrap();
    assert_eq!(default.disk.device, None);
    assert_eq!(default.disk.daily_write_warn, 6);
    let configured = HostConfig::parse(&format!(
        "{base}\n[disk]\ndevice='nvme0n1'\ndaily_write_warn=8\n"
    ))
    .unwrap();
    assert_eq!(configured.disk.device.as_deref(), Some("nvme0n1"));
    assert_eq!(configured.disk.daily_write_warn, 8);
    for bad in ["../sda", "/dev/sda", "", ".", "a/b"] {
        assert!(HostConfig::parse(&format!("{base}\n[disk]\ndevice='{bad}'\n")).is_err());
    }
}

#[test]
fn the_disk_floor_defaults_to_the_larger_of_fifty_gibibytes_and_ten_percent() {
    let disk = HostConfig::parse(CFG).unwrap().disk;
    assert_eq!((disk.min_free_mib, disk.min_free_percent), (50 * 1024, 10));
    // A 100 GiB filesystem: 10% is 10 GiB, so the 50 GiB floor wins; on 1 TiB 10% wins.
    assert_eq!(disk.floor_bytes(100 << 30), 50 << 30);
    assert_eq!(disk.floor_bytes(1 << 40), (1 << 40) / 10);
    let example = HostConfig::parse(example_toml()).unwrap();
    assert_eq!(example.disk, disk);
}

#[test]
fn disk_storage_mounts_are_configured_for_host_path_attribution() {
    let config = HostConfig::parse(&format!("{CFG}\n[disk]\nstorage_mounts = [{{host = '/var/lib/containers', container = '/host-storage'}}]\n")).unwrap();
    let disk = toml::Value::try_from(config.disk).unwrap();
    assert_eq!(
        disk["storage_mounts"][0]["host"].as_str(),
        Some("/var/lib/containers")
    );
    assert_eq!(
        disk["storage_mounts"][0]["container"].as_str(),
        Some("/host-storage")
    );
    for mounts in [
        "[{host='relative', container='/mnt'}]",
        "[{host='/data/../escape', container='/mnt'}]",
        "[{host='/data', container='relative'}]",
        "[{host='/data', container='/a'}, {host='/data', container='/b'}]",
        "[{host='/data', container='/a'}, {host='/other', container='/a'}]",
    ] {
        assert!(HostConfig::parse(&format!("{CFG}\n[disk]\nstorage_mounts = {mounts}\n")).is_err());
    }
    assert!(HostConfig::parse(CFG)
        .unwrap()
        .disk
        .storage_mounts
        .is_empty());
}

#[test]
fn a_disk_table_overrides_only_the_limits_it_names() {
    let config = HostConfig::parse(&format!("{CFG}\n[disk]\nmin_free = \"20GiB\"\n")).unwrap();
    assert_eq!(
        (config.disk.min_free_mib, config.disk.min_free_percent),
        (20 * 1024, 10)
    );
    let config = HostConfig::parse(&format!("{CFG}\n[disk]\nmin_free_percent = 25\n")).unwrap();
    assert_eq!(
        (config.disk.min_free_mib, config.disk.min_free_percent),
        (50 * 1024, 25)
    );
}

#[test]
fn a_bad_disk_limit_names_its_key() {
    assert_eq!(
        refused(&format!("{CFG}\n[disk]\nmin_free = \"0GiB\"\n")).to_string(),
        "host config `disk.min_free` must be above zero"
    );
    assert!(refused(&format!("{CFG}\n[disk]\nmin_free = \"lots\"\n"))
        .to_string()
        .contains("`disk.min_free`"));
    assert_eq!(
        refused(&format!("{CFG}\n[disk]\nmin_free_percent = 101\n")).to_string(),
        "host config `disk.min_free_percent` must be at most 100"
    );
}

#[test]
fn a_snapshot_saved_before_the_disk_floor_gets_the_defaults() {
    let mut old = toml::Value::try_from(HostConfig::parse(CFG).unwrap()).unwrap();
    old.as_table_mut().unwrap().remove("disk");
    let config = old.try_into::<HostConfig>().unwrap();
    assert_eq!(config.disk, HostConfig::parse(CFG).unwrap().disk);
}

#[test]
fn the_container_memory_cap_is_off_by_default_and_in_the_host_example_at_8_gib() {
    assert_eq!(
        HostConfig::parse(CFG).unwrap().container_memory_cap_mib(),
        None
    );
    let capped =
        HostConfig::parse(&format!("{CFG}\n[container]\nmemory_cap = \"8GiB\"\n")).unwrap();
    assert_eq!(capped.container_memory_cap_mib(), Some(8192));
    let example = HostConfig::parse(example_toml()).unwrap();
    assert_eq!(example.container_memory_cap_mib(), Some(8192));
}

#[test]
fn container_tla_lending_defaults_and_cap_are_checked() {
    let default = HostConfig::parse(CFG).unwrap();
    assert!(!default.may_borrow_tla);
    assert_eq!(default.borrow_tla_max_cpus, 0);
    let config = HostConfig::parse(&format!(
        "{CFG}\n[container]\nmay_borrow_tla = true\nborrow_tla_max_cpus = 2\n"
    ))
    .unwrap();
    assert!(config.may_borrow_tla);
    assert_eq!(config.borrow_tla_max_cpus, 2);
    let invalid = refused(&format!(
        "{CFG}\n[container]\nborrow_tla_max_cpus = 10000\n"
    ));
    assert!(matches!(invalid, ConfigError::InvalidBorrowTlaCap));
    let mut old = toml::Value::try_from(config).unwrap();
    old.as_table_mut().unwrap().remove("may_borrow_tla");
    old.as_table_mut().unwrap().remove("borrow_tla_max_cpus");
    let old: HostConfig = old.try_into().unwrap();
    assert!(!old.may_borrow_tla);
    assert_eq!(old.borrow_tla_max_cpus, 0);
}

#[test]
fn a_bad_container_memory_cap_is_refused_naming_the_key() {
    let zero = refused(&format!("{CFG}\n[container]\nmemory_cap = \"0GiB\"\n"));
    assert!(matches!(zero, ConfigError::ZeroContainerCap), "{zero}");
    let bad = refused(&format!("{CFG}\n[container]\nmemory_cap = \"eight\"\n"));
    assert!(bad.to_string().contains("container.memory_cap"), "{bad}");
    assert!(HostConfig::parse(&format!("{CFG}\n[container]\nmemory = \"8GiB\"\n")).is_err());
}

#[test]
fn exclusive_container_memory_cap_is_optional_and_positive() {
    let capped = format!("{CFG}\n[container]\nmemory_cap='8GiB'\n");
    let config = HostConfig::parse(&capped).unwrap();
    let old: HostConfig = toml::Value::try_from(config).unwrap().try_into().unwrap();
    assert_eq!(old.exclusive_container_memory_cap_mib(), Some(8192));
    assert_eq!(
        HostConfig::parse(CFG)
            .unwrap()
            .exclusive_container_memory_cap_mib(),
        None
    );
    let config = HostConfig::parse(&format!(
        "exclusive_container_memory_cap_mib=65536\n{capped}"
    ))
    .unwrap();
    assert_eq!(config.exclusive_container_memory_cap_mib(), Some(65536));
    let zero = refused(&format!("exclusive_container_memory_cap_mib=0\n{CFG}"));
    assert!(
        matches!(zero, ConfigError::ZeroExclusiveContainerCap),
        "{zero}"
    );
}

#[test]
fn a_snapshot_without_the_cap_reads_as_none() {
    let config =
        HostConfig::parse(&format!("{CFG}\n[container]\nmemory_cap = \"8GiB\"\n")).unwrap();
    let mut old = toml::Value::try_from(config).unwrap();
    old.as_table_mut()
        .unwrap()
        .remove("container_memory_cap_mib");
    assert_eq!(
        old.try_into::<HostConfig>()
            .unwrap()
            .container_memory_cap_mib(),
        None
    );
}
