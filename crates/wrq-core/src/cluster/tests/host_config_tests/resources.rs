// Resources tests; included in the original test module.

#[test]
fn the_example_layout_reads_with_its_sizes() {
    let config = HostConfig::parse(example_toml()).unwrap();
    assert_eq!(config.home(Side::Tla), (4..=15).collect::<Vec<_>>());
    assert_eq!(config.home(Side::General), (16..=31).collect::<Vec<_>>());
    assert_eq!(config.total_memory_mib(), 125 * 1024);
    assert_eq!(config.reserve_memory_mib(), 5 * 1024);
    assert_eq!(config.usable_memory_mib(), 120 * 1024);

    let small = config.size(Size::Small);
    assert_eq!(
        (
            small.cpus,
            small.memory_mib,
            small.time_cap_secs,
            small.may_borrow
        ),
        (4, 15 * 1024, 5 * 60, false)
    );
    let medium = config.size(Size::Medium);
    assert_eq!(
        (
            medium.cpus,
            medium.memory_mib,
            medium.time_cap_secs,
            medium.may_borrow
        ),
        (8, 30 * 1024, 30 * 60, false)
    );
    let big = config.size(Size::Big);
    assert_eq!(
        (big.cpus, big.memory_mib, big.time_cap_secs, big.may_borrow),
        (12, 70 * 1024, 3 * 3600, false)
    );
}

#[test]
fn a_size_table_overrides_only_the_fields_it_names() {
    let config = HostConfig::parse(&format!(
        "{CFG}\n[sizes.big]\ncpus = 12\ntime_cap = \"2h\"\nmemory = \"60GiB\"\nmay_borrow = true\n"
    ))
    .unwrap();
    let big = config.size(Size::Big);
    assert_eq!(
        (big.cpus, big.memory_mib, big.time_cap_secs, big.may_borrow),
        (12, 60 * 1024, 7200, true)
    );
    assert_eq!(config.size(Size::Small).cpus, 4);
}

#[test]
fn saved_sizes_require_explicit_whole_second_caps() {
    let config = HostConfig::parse(CFG).unwrap();
    let mut saved = serde_json::to_value(config.size(Size::Medium)).unwrap();
    assert_eq!(saved["time_cap"], "30m");
    assert!(saved.get("time_cap_secs").is_none());
    for invalid in [serde_json::json!(1800), serde_json::json!("1500ms")] {
        saved["time_cap"] = invalid;
        assert!(serde_json::from_value::<crate::SizeSpec>(saved.clone()).is_err());
    }
}

#[test]
fn cpu_lists_are_sorted_whatever_order_they_are_written_in() {
    let config = HostConfig::parse(
        "[cpus]\ntla = [3, 1]\ngeneral = [9, 0]\n[memory]\ntotal = \"8GiB\"\nreserve = \"1GiB\"\n",
    )
    .unwrap();
    assert_eq!(config.home(Side::Tla), [1, 3]);
    assert_eq!(config.home(Side::General), [0, 9]);
}

// r[verify sched.cpu-sets]
#[test]
fn a_cpu_listed_in_both_lists_or_twice_is_refused() {
    let both = CFG.replace("general = [0,", "general = [16, 0,");
    assert!(matches!(refused(&both), ConfigError::CpuListedTwice(16)));
    let twice = CFG.replace("general = [0,", "general = [0, 0,");
    assert!(matches!(refused(&twice), ConfigError::CpuListedTwice(0)));
}

#[test]
fn a_reserve_that_leaves_no_memory_is_refused() {
    let error = refused(&CFG.replace("reserve = \"5GiB\"", "reserve = \"125GiB\""));
    assert!(matches!(
        error,
        ConfigError::ReserveTooLarge {
            total_mib: 128_000,
            reserve_mib: 128_000
        }
    ));
}

#[test]
fn a_malformed_unit_names_the_key_that_holds_it() {
    let error = refused(&CFG.replace("125GiB", "125"));
    assert!(error
        .to_string()
        .starts_with("host config `memory.total`: `125` is not a memory size"));
    let error = refused(&format!("{CFG}\n[sizes.small]\ntime_cap = \"5 min\"\n"));
    assert!(error.to_string().contains("`sizes.small.time_cap`"));
    let error = refused(&format!("{CFG}\n[sizes.medium]\nmemory = \"lots\"\n"));
    assert!(error.to_string().contains("`sizes.medium.memory`"));
    let error = refused(&CFG.replace("reserve = \"5GiB\"", "reserve = \"5\""));
    assert!(error.to_string().contains("`memory.reserve`"));
}

#[test]
fn a_size_of_no_cpus_or_no_memory_is_refused() {
    let error = refused(&format!("{CFG}\n[sizes.big]\ncpus = 0\n"));
    assert_eq!(
        error.to_string(),
        "host config `sizes.big.cpus` must be above zero"
    );
    let error = refused(&format!("{CFG}\n[sizes.small]\nmemory = \"0MiB\"\n"));
    assert_eq!(
        error.to_string(),
        "host config `sizes.small.memory` must be above zero"
    );
}

#[test]
fn text_that_is_not_the_expected_toml_is_refused() {
    assert!(matches!(refused("this is not toml"), ConfigError::Toml(_)));
    assert!(matches!(
        refused("[cpus]\ntla = []\ngeneral = []\n"),
        ConfigError::Toml(_)
    ));
    let unknown = format!("{CFG}\n[sizes.huge]\ncpus = 32\n");
    assert!(matches!(refused(&unknown), ConfigError::Toml(_)));
    assert!(refused("x")
        .to_string()
        .starts_with("the host config is not valid"));
}

#[test]
fn the_reserve_error_names_both_numbers() {
    let message = refused(&CFG.replace("reserve = \"5GiB\"", "reserve = \"200GiB\"")).to_string();
    assert_eq!(
        message,
        "the memory reserve (204800 MiB) must be below the host's memory (128000 MiB)"
    );
}
