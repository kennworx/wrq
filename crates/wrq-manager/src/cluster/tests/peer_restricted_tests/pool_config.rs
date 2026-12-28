#[test]
fn pool_config_parses_and_validates_restricted_intake_and_sandbox_hosts() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("h.toml"),
        "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='4GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let pool_path = dir.path().join("pool.toml");
    fs::write(
        &pool_path,
        concat!(
            "restricted_intake = true\n",
            "sandbox_hosts = [\"sandbox-1\"]\n",
            "[[hosts]]\n",
            "name = \"sandbox-1\"\n",
            "context = \"local\"\n",
            "platform = \"linux/amd64\"\n",
            "kinds = [\"container\"]\n",
            "config = \"h.toml\"\n",
        ),
    )
    .unwrap();
    let loaded = load_configured_pool(&pool_path).unwrap();
    assert!(loaded.restricted_intake);
    assert!(loaded.sandbox_hosts.contains("sandbox-1"));

    // Duplicate or empty sandbox_hosts rejected.
    for bad in [
        "sandbox_hosts = [\"sandbox-1\", \"sandbox-1\"]\n",
        "sandbox_hosts = [\"   \"]\n",
    ] {
        fs::write(
            &pool_path,
            format!(
                "{bad}[[hosts]]\nname = \"sandbox-1\"\ncontext = \"local\"\nplatform = \"linux/amd64\"\nkinds = [\"container\"]\nconfig = \"h.toml\"\n"
            ),
        )
        .unwrap();
        assert!(load_configured_pool(&pool_path).is_err());
    }
}
