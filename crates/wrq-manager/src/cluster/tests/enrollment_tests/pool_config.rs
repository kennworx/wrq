#[test]
fn elastic_pool_config_validates_bounds_platform_kinds_and_credentials() {
    let dir = TempDir::new().unwrap();
    let valid_pool = write_elastic_pool(
        &dir,
        "[[elastic]]\nname = \"gcp-small\"\nprovider = \"gce\"\nproject = \"proj-1\"\nzone = \"europe-west4-a\"\ninstance_group = \"mig-1\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 4\ncredentials_file = \"sa.json\"\n",
    );
    let configured = load_configured_pool(&valid_pool).unwrap();
    assert_eq!(configured.elastic_groups.len(), 1);
    let group = &configured.elastic_groups[0];
    assert_eq!(group.name, "gcp-small");
    assert_eq!(group.kinds, vec![wrq_core::JobKind::Container]);
    assert_eq!(group.scale_out_after_secs, 60);
    assert_eq!(group.idle_secs, 600);
    assert_eq!(group.max_host_hours_per_day, 24);

    // Non-live provider without credentials_file and explicit kinds succeeds.
    let fake_pool = write_elastic_pool(
        &dir,
        "[[elastic]]\nname = \"fake-g\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"mig\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nkinds = [\"container\", \"tla\", \"quint\"]\nmin_hosts = 1\nmax_hosts = 2\n",
    );
    let fake_cfg = load_configured_pool(&fake_pool).unwrap();
    assert_eq!(fake_cfg.elastic_groups[0].kinds.len(), 3);

    // Multi-zone template group with burst default min_hosts = 0 and explicit provisioning_strategy.
    let tpl_pool = write_elastic_pool(
        &dir,
        "[[elastic]]\nname = \"gcp-burst\"\nprovider = \"gce\"\nproject = \"proj-1\"\nzones = [\"europe-west4-a\", \"europe-west4-b\"]\ninstance_template = \"wrq-tpl\"\nprovisioning_strategy = \"try_spot_then_std\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmax_hosts = 4\ncredentials_file = \"sa.json\"\n",
    );
    let tpl_cfg = load_configured_pool(&tpl_pool).unwrap();
    let burst = &tpl_cfg.elastic_groups[0];
    assert_eq!(burst.min_hosts, 0);
    assert_eq!(burst.zones, vec!["europe-west4-a", "europe-west4-b"]);
    assert!(burst.allows_zone("europe-west4-b"));
    assert!(!burst.allows_zone("us-central1-a"));
    assert_eq!(burst.instance_template.as_deref(), Some("wrq-tpl"));
    assert_eq!(
        burst.provisioning_strategy,
        crate::pool_config::ProvisioningStrategy::TrySpotThenStd
    );

    let bad_tpl = dir.path().join("bad-host.toml");
    fs::write(&bad_tpl, "not valid toml = = =").unwrap();

    // Invalid cases: empty name, min_hosts > max_hosts, missing platform, empty platform,
    // missing credentials_file for gce, nonexistent credentials_file, duplicate group name,
    // missing host_template, invalid host_template.
    for bad in [
        "[[elastic]]\nname = \"\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"bad-bounds\"\nprovider = \"gce\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 5\nmax_hosts = 2\ncredentials_file = \"sa.json\"\n",
        "[[elastic]]\nname = \"no-plat\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"empty-plat\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"no-creds\"\nprovider = \"gce\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"missing-creds\"\nprovider = \"gce\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 2\ncredentials_file = \"nope.json\"\n",
        "[[elastic]]\nname = \"dup\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 2\n\n[[elastic]]\nname = \"dup\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmin_hosts = 0\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"no-tpl\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"missing.toml\"\nmin_hosts = 0\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"bad-tpl\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"z\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"bad-host.toml\"\nmin_hosts = 0\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"both-zones\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"a\"\nzones = [\"b\"]\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"empty-zone\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"\"\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"dup-zones\"\nprovider = \"fake\"\nproject = \"p\"\nzones = [\"a\", \"a\"]\ninstance_template = \"t\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"multi-zone-mig\"\nprovider = \"fake\"\nproject = \"p\"\nzones = [\"a\", \"b\"]\ninstance_group = \"m\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmax_hosts = 2\n",
        "[[elastic]]\nname = \"both-mig-tpl\"\nprovider = \"fake\"\nproject = \"p\"\nzone = \"a\"\ninstance_group = \"m\"\ninstance_template = \"t\"\nplatform = \"linux/amd64\"\nhost_template = \"host.toml\"\nmax_hosts = 2\n",
    ] {
        let p = write_elastic_pool(&dir, bad);
        assert!(load_configured_pool(&p).is_err(), "expected error for:\n{bad}");
    }
}
