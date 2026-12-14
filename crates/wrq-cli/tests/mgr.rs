//! The mgr identity command uses the coordinator's private, persistent key file.

use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn malformed_pool_toml_does_not_reveal_the_mgr_key_path() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let pool = dir.path().join("pool.toml");
    let private_path = "private-mgr-key-location";
    fs::write(
        &pool,
        format!("hosts=[]\nmgr={{key_file='{private_path}', typo=true}}\n"),
    )
    .unwrap();

    for args in [&["coordinate", "--pool"][..], &["mgr", "id", "--pool"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(args)
            .arg(&pool)
            .env("WRQ_ROOT", dir.path().join("state"))
            .env("WRQ_HTTP_ADDR", "not-a-socket-address")
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(output.stdout.is_empty());
        let diagnostic = String::from_utf8_lossy(&output.stderr);
        assert!(diagnostic.contains("line 2: invalid pool TOML"));
        assert!(!diagnostic.contains(private_path));
    }
}

#[test]
fn mgr_id_prints_only_the_public_key_created_at_startup() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let pool = dir.path().join("pool.toml");
    let key_file = dir.path().join("private-mgr-key");
    fs::write(
        dir.path().join("host.toml"),
        "[cpus]\ntla=[]\ngeneral=[0]\n[memory]\ntotal='2GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    fs::write(
        &pool,
        "[[hosts]]\nname='local'\ncontext='default'\nplatform='linux/amd64'\nkinds=['container']\nconfig='host.toml'\n[mgr]\nkey_file='private-mgr-key'\n",
    )
    .unwrap();
    let id = || {
        Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["mgr", "id", "--pool"])
            .arg(&pool)
            .output()
            .unwrap()
    };
    assert!(!id().status.success());
    assert!(!key_file.exists());
    let startup = || {
        Command::new(env!("CARGO_BIN_EXE_wrq"))
            .args(["coordinate", "--pool"])
            .arg(&pool)
            .env("WRQ_ROOT", dir.path().join("state"))
            // Fail at bind, after loading the config and creating the key, without serving.
            .env("WRQ_HTTP_ADDR", "not-a-socket-address")
            .output()
            .unwrap()
    };
    let first = startup();
    assert!(!first.status.success());
    assert_eq!(
        fs::metadata(&key_file).unwrap().permissions().mode() & 0o7777,
        0o600
    );
    let bytes = fs::read(&key_file).unwrap();
    let printed = id();
    assert!(printed.status.success());
    assert!(printed.stderr.is_empty());
    let public = std::str::from_utf8(&printed.stdout)
        .unwrap()
        .strip_suffix('\n')
        .unwrap();
    assert!(public.len() == 64 && public.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let second = startup();
    assert!(fs::read(&key_file).unwrap() == bytes);
    assert!(id().stdout == printed.stdout);
    let hex = bytes.iter().fold(String::new(), |mut hex, byte| {
        use std::fmt::Write as _;
        write!(hex, "{byte:02x}").unwrap();
        hex
    });
    fs::write(&key_file, [&bytes[..], b"extra"].concat()).unwrap();
    let malformed = startup();
    assert!(!malformed.status.success());
    let diagnostic = String::from_utf8_lossy(&malformed.stderr);
    assert!(diagnostic.contains("line 8") && diagnostic.contains("invalid mgr key file"));
    for output in [first, second, printed, malformed] {
        for stream in [output.stdout, output.stderr] {
            assert!(!stream.windows(bytes.len()).any(|part| part == bytes));
            let text = String::from_utf8_lossy(&stream);
            assert!(!text.contains(&hex));
            assert!(!text.contains("private-mgr-key"));
        }
    }
}
