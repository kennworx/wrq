#[test]
fn rerun_on_loss_survives_restart_without_exposing_it_to_legacy_toml_parsers() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let config = crate::store_tests::state().ledger.config().clone();
    let open = || {
        Manager::open(
            SqliteStore::open(&path).unwrap(),
            dir.path().into(),
            config.clone(),
            120_000,
        )
        .unwrap()
    };
    let mut coordinator = open();
    let mut declared = submission();
    declared.job_file.push_str("\nrerun_on_loss = true\n");
    let mut submit = Request::new("submit");
    submit.submission = Some(declared.clone());
    assert!(coordinator.handle(&submit, 0).unwrap().jobs[0].rerun_on_loss);
    drop(coordinator);
    let mut recovered = open();
    let saved = &recovered.state.jobs[&declared.id];
    assert!(saved.rerun_on_loss);
    assert!(!saved.job_file.contains("rerun_on_loss"));
    assert!(wrq_core::JobFile::parse(&saved.job_file).is_ok());
    assert!(recovered.handle(&submit, 1).unwrap().jobs[0].rerun_on_loss);
    declared.job_file = declared.job_file.replace("true", "false");
    submit.submission = Some(declared);
    let refused = recovered.handle(&submit, 2).unwrap_err();
    assert!(refused.to_string().contains("submission id already exists"));
}

// r[verify jobs.env-privacy]
#[test]
fn public_job_records_and_debug_keep_environment_values_private() {
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let path = dir.path().join("state.sqlite");
    let config = crate::store_tests::state().ledger.config().clone();
    let mut coordinator = Manager::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        config.clone(),
        120_000,
    )
    .unwrap();
    let mut submit = Request::new("submit");
    let mut declaration = submission();
    declaration
        .job_file
        .push_str("\nenv={TOKEN='private-token'}\n");
    let original = declaration.job_file.clone();
    submit.submission = Some(declaration);
    let submitted = coordinator.handle(&submit, 0).unwrap();
    for reply in [
        submitted,
        coordinator.handle(&Request::new("status"), 1).unwrap(),
        coordinator.handle(&Request::new("ls"), 1).unwrap(),
    ] {
        assert_eq!(reply.jobs[0].job_file, "");
        assert!(!serde_json::to_string(&reply.jobs)
            .unwrap()
            .contains("private-token"));
        assert!(!format!("{reply:?}").contains("private-token"));
    }
    assert!(!format!("{submit:?}").contains("private-token"));
    assert!(!format!("{:?}", coordinator.state).contains("private-token"));
    drop(coordinator);
    let recovered = Manager::open(
        SqliteStore::open(&path).unwrap(),
        dir.path().into(),
        config,
        120_000,
    )
    .unwrap();
    assert_eq!(recovered.state.jobs["job-1"].job_file, original);
    let parsed = wrq_core::JobFile::parse(&recovered.state.jobs["job-1"].job_file).unwrap();
    assert_eq!(
        parsed
            .job("gate")
            .unwrap()
            .env
            .values()
            .get("TOKEN")
            .unwrap(),
        "private-token"
    );
}

pub(crate) fn tla_submission() -> Submission {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::io::Write;
    let contents = wrq_core::TlaContents::new(
        vec![
            wrq_core::TlaFile {
                path: "model/Spec.tla".into(),
                bytes: b"---- MODULE Spec ----\n====".to_vec(),
            },
            wrq_core::TlaFile {
                path: "model/job.cfg".into(),
                bytes: b"\\* must fail Safety\nINVARIANT Safety".to_vec(),
            },
        ],
        wrq_core::TlaLimits::default(),
    )
    .unwrap();
    let id = wrq_core::tla_id(&wrq_core::tla_manifest("Spec", &contents, &[], "tlx abc"));
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&contents.tarball().unwrap()).unwrap();
    Submission {
        id,
        source: submission().source,
        job_file: "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['Spec.cfg']".into(),
        name: "model".into(),
        args: vec![],
        archive: STANDARD.encode(encoder.finish().unwrap()),
        lease: None,
        lease_window_ms: None,
        rerun_on_loss: false,
        critical: false,
        no_cache: false,
        tla: Some(wrq_core::TlaInput {
            configuration: "Spec.cfg".into(),
            size: None,
            identity: "tlx abc".into(),
        }),
        expect_source_sha256: None,
    }
}

/// A Quint submission of the holder model that expects `Safe` to fail.
pub(crate) fn quint_submission() -> Submission {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use std::io::Write;
    let text = "[jobs.model]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']\nmust_fail='Safe'";
    let file = wrq_core::JobFile::parse(text).unwrap();
    let job = file.quint("model").unwrap().unwrap();
    let contents = wrq_core::TlaContents::new(
        vec![wrq_core::TlaFile {
            path: "model/holder.qnt".into(),
            bytes: b"module holder {}".to_vec(),
        }],
        wrq_core::TlaLimits::default(),
    )
    .unwrap();
    let identity = "tlx abc; quint c61f2fe6b42eec930d917571e38c8efed1e55250; apalache 0.62.4";
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&contents.tarball().unwrap()).unwrap();
    let mut submission = tla_submission();
    submission.id = wrq_core::tla_id(&wrq_core::tla_manifest(
        &job.module,
        &contents,
        &job.identity_options("holder.qnt"),
        identity,
    ));
    submission.job_file = text.into();
    submission.archive = STANDARD.encode(encoder.finish().unwrap());
    submission.tla.as_mut().unwrap().configuration = "holder.qnt".into();
    submission.tla.as_mut().unwrap().identity = identity.into();
    submission
}
