#[test]
fn image_previews_refuse_missing_metadata_and_yes_never_contacts_runner() {
    let fixture = Fixture::new();
    for args in [
        vec!["images", "prune"],
        vec!["images", "prune", "--dry-run", "--json"],
    ] {
        let output = fixture.cmd(&args).output().unwrap();
        assert_eq!(output.status.code(), Some(2));
        assert!(String::from_utf8_lossy(&output.stdout)
            .contains("removal needs --adopt-unlabelled --yes"));
        assert!(String::from_utf8_lossy(&output.stderr).contains("error: image retention metadata is not recorded yet (the previous version and its needed image ids): the version-switch prune of B2c provides it"));
    }
    fs::write(fixture.root().join("state/disconnect"), "").unwrap();
    let output = fixture.cmd(&["images", "prune", "--yes"]).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(!fixture.root().join("state/reconnect-attempts").exists());
}

#[test]
fn an_old_coordinator_preview_prints_but_cannot_be_confirmed() {
    let fixture = Fixture::new();
    let root = fixture.root();
    let preview = root.join("old-preview.sqlite");
    let response = wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        image_inventory: Some("old inventory\n".into()),
        adoption_preview: Some(wrq_runner::AdoptionPreview {
            host: None,
            min_age_s: 86400,
            dangling: false,
            images: vec![],
        }),
        ..Default::default()
    };
    fs::write(
        root.join("state/old-response"),
        serde_json::to_vec(&response).unwrap(),
    )
    .unwrap();
    let shim = root.join("bin/docker");
    fs::write(
        &shim,
        "#!/bin/sh\ncat >/dev/null\ncat \"$WRQ_ROOT/old-response\"\n",
    )
    .unwrap();
    fs::set_permissions(&shim, fs::Permissions::from_mode(0o755)).unwrap();
    let dry = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--preview-file",
            preview.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        dry.status.success(),
        "{}",
        String::from_utf8_lossy(&dry.stderr)
    );
    assert!(String::from_utf8_lossy(&dry.stdout).contains("old inventory"));
    let yes = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--from-preview",
            preview.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!yes.status.success());
    assert!(
        String::from_utf8_lossy(&yes.stderr).contains("regenerate the preview with this client")
    );
}

#[test]
fn legacy_hostless_preview_is_refused() {
    let fixture = Fixture::new();
    let path = fixture.root().join("legacy.json");
    fs::write(&path, r#"{"min_age_s":86400,"dangling":false,"images":[]}"#).unwrap();
    let output = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--from-preview",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("regenerate the preview with this client")
    );
}

#[test]
fn hostless_preview_cannot_be_confirmed_on_another_service() {
    let first = Fixture::new();
    let second = Fixture::new();
    let path = first.root().join("preview.sqlite");
    let preview = first
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--preview-file",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let confirm = second
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--from-preview",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        !confirm.status.success(),
        "confirmation on a different service succeeded"
    );
}

#[test]
fn a_preview_remembers_its_host() {
    let fixture = Fixture::new();
    let host = format!(
        "client-{}",
        fixture.root().file_name().unwrap().to_string_lossy()
    );
    let path = fixture.root().join("host-preview.sqlite");
    let output = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--host",
            &host,
            "--preview-file",
            path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let preview = wrq_runner::AdoptionPreview::load(&path).unwrap();
    assert_eq!(preview.host.as_deref(), Some(host.as_str()));
}

#[test]
fn yes_with_a_preview_of_another_host_is_refused() {
    let fixture = Fixture::new();
    let path = fixture.root().join("host-preview.sqlite");
    wrq_runner::AdoptionPreview {
        host: Some("first".into()),
        min_age_s: 86400,
        dangling: false,
        images: vec![],
    }
    .save(&path)
    .unwrap();
    for args in [vec!["--host", "second"], vec![]] {
        let mut command = fixture.cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--from-preview",
            path.to_str().unwrap(),
        ]);
        let output = command.args(args).output().unwrap();
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && error.contains("first"),
            "{error}"
        );
    }
}

#[test]
fn without_yes_nothing_is_removed() {
    let fixture = Fixture::new();
    let fake = fixture.docker.as_ref().unwrap();
    fake.image("wrq-old:latest", &fixture.root());
    let preview = fixture.root().join("approved.sqlite");
    let preview = preview.to_str().unwrap();
    let output = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--min-age",
            "0s",
            "--preview-file",
            preview,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("would remove"));
    let output = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--min-age",
            "0s",
            "--from-preview",
            preview,
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("removed "));
}

#[test]
fn an_image_that_appeared_after_the_preview_is_not_removed() {
    let fixture = Fixture::new();
    let fake = fixture.docker.as_ref().unwrap();
    let file = fixture.root().join("preview.sqlite");
    let file = file.to_str().unwrap();
    fake.image("wrq-before:latest", &fixture.root());
    let preview = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--min-age",
            "0s",
            "--preview-file",
            file,
        ])
        .output()
        .unwrap();
    assert!(
        preview.status.success(),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    assert_eq!(
        fs::metadata(file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    fake.image("wrq-after:latest", &fixture.root());
    let yes = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--min-age",
            "0s",
            "--from-preview",
            file,
        ])
        .output()
        .unwrap();
    assert!(
        yes.status.success(),
        "{}",
        String::from_utf8_lossy(&yes.stderr)
    );
    assert_eq!(
        fake.docker(&["image", "inspect", "wrq-after:latest"]).code,
        0
    );
    assert_eq!(fake.docker(&["image", "rm", "wrq-after:latest"]).code, 0);
}

#[test]
fn an_image_that_became_eligible_after_the_preview_is_not_removed() {
    let fixture = Fixture::new();
    let fake = fixture.docker.as_ref().unwrap();
    fake.image("wrq-used:latest", &fixture.root());
    let container = fake.docker(&["create", "wrq-used:latest"]);
    let file = fixture.root().join("preview.sqlite");
    let path = file.to_str().unwrap();
    let preview = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--min-age",
            "0s",
            "--preview-file",
            path,
        ])
        .output()
        .unwrap();
    assert!(preview.status.success());
    assert_eq!(fake.docker(&["rm", container.text().trim()]).code, 0);
    let yes = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--min-age",
            "0s",
            "--from-preview",
            path,
        ])
        .output()
        .unwrap();
    assert!(yes.status.success());
    assert_eq!(
        fake.docker(&["image", "inspect", "wrq-used:latest"]).code,
        0
    );
    assert_eq!(fake.docker(&["image", "rm", "wrq-used:latest"]).code, 0);
}

#[test]
fn invalid_preview_files_are_refused() {
    let fixture = Fixture::new();
    let file = fixture.root().join("preview.sqlite");
    let path = file.to_str().unwrap();
    let run = || {
        fixture
            .cmd(&[
                "images",
                "prune",
                "--adopt-unlabelled",
                "--yes",
                "--from-preview",
                path,
            ])
            .output()
            .unwrap()
    };
    assert!(!run().status.success());
    fs::write(&file, "not a database").unwrap();
    assert!(!run().status.success());
    fs::remove_file(&file).unwrap();
    wrq_runner::AdoptionPreview {
        host: Some("host".into()),
        min_age_s: 86400,
        dangling: false,
        images: vec![wrq_runner::PreviewImage {
            id: String::new(),
            names: vec!["wrq-a".into()],
        }],
    }
    .save(&file)
    .unwrap();
    assert!(String::from_utf8_lossy(&run().stderr).contains("malformed preview file"));
    let db = rusqlite::Connection::open(&file).unwrap();
    db.execute("DELETE FROM names", []).unwrap();
    wrq_runner::AdoptionPreview::load(&file).unwrap_err();
    db.execute("DELETE FROM images", []).unwrap();
    wrq_runner::AdoptionPreview::load(&file).unwrap_err();
}

#[test]
fn yes_without_a_preview_file_is_refused() {
    let fixture = Fixture::new();
    let output = fixture
        .cmd(&["images", "prune", "--adopt-unlabelled", "--yes"])
        .output()
        .unwrap();
    assert!(!output.status.success());
}

#[test]
fn a_changed_policy_is_refused() {
    let fixture = Fixture::new();
    let file = fixture.root().join("preview.sqlite");
    let file = file.to_str().unwrap();
    assert!(fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--min-age",
            "0s",
            "--preview-file",
            file
        ])
        .output()
        .unwrap()
        .status
        .success());
    let output = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--yes",
            "--min-age",
            "1h",
            "--from-preview",
            file,
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("policy"));
}

#[test]
fn an_existing_preview_file_is_not_overwritten() {
    let fixture = Fixture::new();
    let file = fixture.root().join("preview.sqlite");
    fs::write(&file, "untouched").unwrap();
    let output = fixture
        .cmd(&[
            "images",
            "prune",
            "--adopt-unlabelled",
            "--preview-file",
            file.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert_eq!(fs::read_to_string(file).unwrap(), "untouched");
}
