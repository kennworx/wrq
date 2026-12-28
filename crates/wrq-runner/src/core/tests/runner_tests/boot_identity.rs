#[test]
fn boot_identity_is_nonempty_and_stable() {
    let first = boot_id().unwrap();
    assert_ne!(first, "");
    assert_eq!(boot_id().unwrap(), first);
    #[cfg(target_os = "linux")]
    assert_eq!(
        first,
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
            .unwrap()
            .trim()
    );
    #[cfg(target_os = "macos")]
    {
        let output = std::process::Command::new("sysctl")
            .args(["-n", "kern.bootsessionuuid"])
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(first, String::from_utf8_lossy(&output.stdout).trim());
    }
}

#[test]
fn macos_boot_identity_rejects_failed_and_empty_observations() {
    use crate::runner::macos_boot_id;
    for (text, status) in [("boot", "1"), ("", "0"), (" \n\t", "0")] {
        macos_boot_id(&mut sysctl(text, text, status)).unwrap_err();
    }
}

#[test]
fn macos_boot_identity_survives_clock_corrections_and_changes_on_reboot() {
    use crate::runner::macos_boot_id;
    let session = "586F4A04-E676-439C-BE18-717627D47AC5";
    let saved = macos_boot_id(&mut sysctl(session, "{ sec = 1000, usec = 0 }", "0")).unwrap();
    // XNU adjusts kern.boottime backwards/forwards with the calendar clock in one boot.
    for corrected in ["{ sec = 900, usec = 0 }", "{ sec = 1100, usec = 0 }"] {
        let current = macos_boot_id(&mut sysctl(session, corrected, "0")).unwrap();
        assert_eq!(
            saved, current,
            "a clock correction must not report a reboot"
        );
    }
    assert_eq!(saved, session);
    let rebooted = macos_boot_id(&mut sysctl(
        "E90032B4-6D92-49D6-83CE-B90B612EE428",
        "{ sec = 1000, usec = 0 }",
        "0",
    ))
    .unwrap();
    assert_ne!(
        saved, rebooted,
        "a new boot session must still report a reboot"
    );
}

fn sysctl(session: &str, boot_time: &str, status: &str) -> std::process::Command {
    let mut command = std::process::Command::new("sh");
    // Model the two kernel observations without changing the host clock or process-wide PATH.
    command
        .args([
            "-c",
            r#"
test "$1" = -n || exit 2
case "$2" in
    kern.boottime) printf '%s\n' "$WRQ_TEST_BOOT_TIME" ;;
    kern.bootsessionuuid) printf '%s\n' "$WRQ_TEST_BOOT_ID" ;;
    *) exit 2;;
esac
exit "$WRQ_TEST_STATUS"
"#,
            "sysctl",
        ])
        .env("WRQ_TEST_BOOT_ID", session)
        .env("WRQ_TEST_BOOT_TIME", boot_time)
        .env("WRQ_TEST_STATUS", status);
    command
}
