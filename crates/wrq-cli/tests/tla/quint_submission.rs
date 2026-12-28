#[test]
fn quint_submit_packages_sources_and_identifies_expectation() {
    let fixture = Fixture::new();
    let declaration = "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']";
    fs::write(fixture.root().join(".wrq.toml"), declaration).unwrap();
    fs::write(fixture.root().join("holder.qnt"), "module holder {}\n").unwrap();
    let output = fixture.cmd(&["submit", "q"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let first = String::from_utf8(output.stdout).unwrap();
    fs::create_dir(fixture.root().join("scratch")).unwrap();
    fs::write(fixture.root().join(".gitignore"), "scratch/\n").unwrap();
    fs::write(fixture.root().join("scratch/ignored.qnt"), "ignored").unwrap();
    let output = fixture.cmd(&["submit", "q"]).output().unwrap();
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        first,
        "ignored scratch files are not model inputs"
    );
    fs::remove_dir_all(fixture.root().join("scratch")).unwrap();
    fs::write(
        fixture.root().join(".wrq.toml"),
        format!("{declaration}\nmust_fail='Safe'\n"),
    )
    .unwrap();
    let output = fixture.cmd(&["submit", "q"]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_ne!(first, String::from_utf8(output.stdout).unwrap());
}

#[test]
fn quint_submission_rejects_symlinks_and_size_limits() {
    use std::os::unix::fs::symlink;
    let fixture = Fixture::new();
    fs::write(fixture.root().join(".wrq.toml"), "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']").unwrap();
    fs::write(fixture.root().join("holder.qnt"), "module holder {}\n").unwrap();
    symlink("holder.qnt", fixture.root().join("linked.qnt")).unwrap();
    let output = fixture.cmd(&["submit", "q"]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not a regular file"));
    fs::remove_file(fixture.root().join("linked.qnt")).unwrap();
    let mut response: Response =
        serde_json::from_slice(&fs::read(fixture.root().join("policy.json")).unwrap()).unwrap();
    response.tla_policy.as_mut().unwrap().max_bytes = 1;
    fs::write(
        fixture.root().join("policy.json"),
        serde_json::to_vec(&response).unwrap(),
    )
    .unwrap();
    let output = fixture.cmd(&["submit", "q"]).output().unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("size limit"));
}

#[test]
fn quint_nested_job_file_preserves_paths_for_imports() {
    let fixture = Fixture::new();
    fs::create_dir(fixture.root().join("specs")).unwrap();
    fs::write(fixture.root().join("specs/jobs.toml"), "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']").unwrap();
    fs::write(
        fixture.root().join("specs/holder.qnt"),
        "module holder {\n  import shared.*\n    from /* library */ \"../lib/shared\"\n  // import omitted.* from \"../other/omitted\"\n  val example = \"from\"\n}\n",
    )
    .unwrap();
    fs::write(
        fixture.root().join("lib/shared.qnt"),
        "module shared { import leaf.* from \"./leaf\" }\n",
    )
    .unwrap();
    fs::write(fixture.root().join("lib/leaf.qnt"), "module leaf {}\n").unwrap();
    fs::create_dir(fixture.root().join("other")).unwrap();
    let unrelated = fixture.root().join("other/omitted.qnt");
    fs::write(&unrelated, "module omitted {}\n").unwrap();
    let output = fixture
        .cmd(&["submit", "-f", "specs/jobs.toml", "q"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let request: Request =
        serde_json::from_slice(&fs::read(fixture.root().join("submit.json")).unwrap()).unwrap();
    let submission = request.submission.unwrap();
    assert_eq!(submission.tla.unwrap().configuration, "specs/holder.qnt");
    let packed = STANDARD.decode(submission.archive).unwrap();
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(packed.as_slice()));
    let paths: Vec<_> = archive
        .entries()
        .unwrap()
        .map(|entry| {
            entry
                .unwrap()
                .path()
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert_eq!(
        paths,
        [
            "model/lib/leaf.qnt",
            "model/lib/shared.qnt",
            "model/specs/holder.qnt"
        ]
    );
    let submit = || {
        fixture
            .cmd(&["submit", "-f", "specs/jobs.toml", "q"])
            .output()
            .unwrap()
    };
    fs::write(&unrelated, "module omitted { val n = 1 }\n").unwrap();
    assert_eq!(submit().stdout, output.stdout);
    fs::write(
        fixture.root().join("lib/leaf.qnt"),
        "module leaf { val n = 1 }\n",
    )
    .unwrap();
    let changed = submit();
    assert!(changed.status.success());
    assert_ne!(changed.stdout, output.stdout);
    fs::remove_file(fixture.root().join("lib/leaf.qnt")).unwrap();
    let missing = submit();
    assert!(!missing.status.success());
    let error = String::from_utf8_lossy(&missing.stderr);
    assert!(
        error.contains("specs/holder.qnt")
            && error.contains("undeclared import")
            && error.contains("lib/leaf.qnt"),
        "{error}"
    );
    for bad in ["/leaf", "../../leaf", "../lib/bad name"] {
        fs::write(
            fixture.root().join("lib/shared.qnt"),
            format!("module shared {{ import leaf.* from \"{bad}\" }}\n"),
        )
        .unwrap();
        let invalid = submit();
        assert!(!invalid.status.success());
        assert!(String::from_utf8_lossy(&invalid.stderr).contains("invalid import"));
    }
    fs::write(fixture.root().join("lib/shared.qnt"), [0xff]).unwrap();
    let invalid = submit();
    assert!(!invalid.status.success());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("is not UTF-8"));
}
