use super::{beside, check_platform, default_dir, first_writable, standard_dir};
use std::{fs, path::Path, time::Duration};

fn scripted_download(
    replies: &[(&str, u16, &str)],
    delay: Duration,
) -> anyhow::Result<super::Client> {
    use wrq_runner::test_http::{Response, Server};

    let server = Server::http("127.0.0.1:0")?;
    let url = format!("http://{}", server.server_addr());
    std::thread::scope(|scope| {
        let peer = scope.spawn(move || -> anyhow::Result<()> {
            for &(path, status, body) in replies {
                let request = server
                    .recv_timeout(Duration::from_secs(2))?
                    .ok_or_else(|| anyhow::anyhow!("timed out waiting for {path}"))?;
                anyhow::ensure!(
                    request.url() == path,
                    "expected {path}, got {}",
                    request.url()
                );
                if !delay.is_zero() {
                    wrq_runner::clock::sleep_blocking(delay);
                }
                request.respond(Response::from_string(body).with_status_code(status))?;
            }
            Ok(())
        });
        let result = super::over_http(&url);
        peer.join()
            .map_err(|_panic| anyhow::anyhow!("download fixture panicked"))??;
        result
    })
}

#[test]
fn http_client_download_can_transfer_past_the_ordinary_call_deadline() {
    use crate::http_transport::deadline_fixture::{enable, TICK};

    enable();
    let fetched = scripted_download(
        &[
            ("/download/wrq.sha256", 200, "test-sum"),
            ("/download/wrq", 200, "binary"),
        ],
        TICK * 13,
    )
    .unwrap();
    assert_eq!(fetched.sha256, "test-sum");
    assert_eq!(fetched.bytes, b"binary");
}

// r[verify client.update-checksum]
#[test]
fn checksum_and_download_share_one_retry_when_the_client_changes() {
    for download_status in [200, 412] {
        let result = scripted_download(
            &[
                ("/download/wrq.sha256", 412, "changed"),
                ("/download/wrq.sha256", 200, "new-sum"),
                ("/download/wrq", download_status, "new-client"),
            ],
            Duration::ZERO,
        );
        if download_status == 200 {
            let client = result.unwrap();
            assert_eq!(client.sha256, "new-sum");
            assert_eq!(client.bytes, b"new-client");
        } else {
            assert_eq!(
                result.err().unwrap().to_string(),
                "runner client changed during download"
            );
        }
    }
}

#[test]
fn the_first_directory_a_file_can_be_made_in_is_chosen_and_made() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let file = dir.path().join("a-file");
    fs::write(&file, "").unwrap();
    let blocked = file.join("bin"); // under a file, whoever runs this
    let home = dir.path().join("home/.local/bin");
    let dirs = [blocked.clone(), home.clone()];
    assert_eq!(first_writable(&dirs), Some(&home));
    assert!(home.is_dir());
    assert!(first_writable(&[blocked]).is_none());
}

#[test]
fn install_goes_to_the_system_directory_else_the_users_local_bin() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let file = dir.path().join("a-file");
    fs::write(&file, "").unwrap();
    let blocked = file.join("bin");
    let system = dir.path().join("system");
    assert_eq!(standard_dir(&system, None).unwrap(), system);
    assert_eq!(
        standard_dir(&blocked, Some(dir.path().to_path_buf())).unwrap(),
        dir.path().join(".local/bin")
    );
    let error = standard_dir(&blocked, None).unwrap_err();
    assert!(error.to_string().contains("--to"));
}

#[test]
fn a_name_gets_its_suffix_whatever_dots_it_has() {
    assert_eq!(
        beside(Path::new("/a/wrq-1.2"), ".old"),
        Path::new("/a/wrq-1.2.old")
    );
}

#[test]
fn the_default_directory_is_the_system_one_or_the_users() {
    let dir = default_dir().unwrap();
    assert!(dir.ends_with("bin"), "{}", dir.display());
}

#[test]
fn only_a_linux_x86_64_machine_can_take_the_runners_client() {
    check_platform("linux", "x86_64").unwrap();
    for (os, arch) in [
        ("macos", "aarch64"),
        ("macos", "x86_64"),
        ("linux", "aarch64"),
    ] {
        let error = check_platform(os, arch).unwrap_err().to_string();
        assert!(
            error.contains("Linux x86-64") && error.contains(&format!("{os}/{arch}")),
            "{error}"
        );
    }
}
