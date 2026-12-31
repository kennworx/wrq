#[test]
fn image_preview_renders_text_json_and_rejects_empty_reply() {
    let plan = || wrq_manager::Response {
        image_plan: Some(wrq_runner::ImagePrunePreview {
            text: "would remove 0 images\n".into(),
            would_remove: 0,
            keep: 1,
            bytes: 0,
        }),
        ..Default::default()
    };
    for json in [false, true] {
        let mut out = Vec::new();
        assert_eq!(
            crate::client::images_prune_with(false, json, &mut out, || Ok(plan())).unwrap(),
            0
        );
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains(if json {
            "\"would_remove\":0"
        } else {
            "would remove 0 images"
        }));
    }
    assert!(
        crate::client::images_prune_with(false, false, &mut Vec::new(), || Ok(Default::default()))
            .is_err()
    );
}

#[test]
fn image_build_operator_uses_one_explicit_exec_target() {
    let fake = super::vm_stub::VmExecStub::on_path();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("XDG_CONFIG_HOME", root.path());
    let http = wrq_runner::test_http::Server::http("127.0.0.1:0").unwrap();
    std::env::set_var("WRQ_URL", format!("http://{}", http.server_addr()));
    std::env::set_var("WRQ_CALL_SECS", "1");
    std::env::set_var("WRQ_CONTEXT", "other-context");
    std::env::set_var("WRQ_RUNNER_CONTAINER", "other-container");
    let missing_target = crate::cli::parse(["wrq", "images", "build", "status"]).unwrap_err();
    assert_eq!(
        missing_target.kind(),
        clap::error::ErrorKind::MissingRequiredArgument
    );
    let key = "a".repeat(64);
    let stop = std::sync::atomic::AtomicBool::new(false);
    for (action, args, report) in [
        ("status", vec!["status"], format!("{key} idle 60s")),
        (
            "stop",
            vec!["stop", &key],
            "verified terminal rejection".into(),
        ),
    ] {
        let verb = format!("images-build-{action}");
        let reply = serde_json::to_string(&wrq_manager::Response {
            version: wrq_core::PROTOCOL_VERSION,
            progress: report.clone(),
            ..Default::default()
        })
        .unwrap();
        fake.vm_response("canary", &verb, &reply);
        let (command, _) = crate::cli::parse(
            [
                "wrq",
                "images",
                "build",
                "--target",
                "canary-context/canary",
                "--host",
                "test",
            ]
            .into_iter()
            .chain(args),
        )
        .unwrap();
        let mut out = Vec::new();
        assert_eq!(
            crate::client::execute_with_stop(&command, &mut out, &stop).unwrap(),
            0
        );
        assert_eq!(out, format!("{report}\n").as_bytes());
    }
    let mut request = wrq_manager::Request::new("images-build-stop");
    request.host = Some("test".into());
    request.id = Some(key.clone());
    fake.vm_response("canary", "images-build-stop", "");
    let error = crate::transport::image_build(&request, "canary-context/canary").unwrap_err();
    assert!(error.to_string().contains("outcome unknown"));
    for (target, expected) in [
        ("canary-context", "--target must be"),
        ("canary-context/-invalid", "is not a name"),
    ] {
        let error = crate::transport::image_build(&request, target).unwrap_err();
        assert!(error.to_string().contains(expected));
    }
    let requests = fake.vm_requests();
    assert_eq!(requests.len(), 3, "no retries or fallback");
    for (body, id) in requests.iter().zip([None, Some(&key), Some(&key)]) {
        let req: wrq_manager::Request = serde_json::from_str(body).unwrap();
        assert_eq!(req.host.as_deref(), Some("test"));
        assert_eq!(req.id.as_ref(), id);
    }
    assert_eq!(
        fake.calls()
            .iter()
            .filter(|call| call.contains("--context canary-context exec -i canary"))
            .count(),
        3
    );
    let status = wrq_manager::Request::new("images-build-status");
    let missing = crate::transport::image_build(&status, "canary-context/missing").unwrap_err();
    assert!(missing
        .to_string()
        .contains("no container missing on explicit Docker context canary-context"));
    assert!(http.try_recv().unwrap().is_none());
}

// r[verify cluster.image-apply]
#[test]
fn clean_job_images_requires_both_flags_to_apply() {
    let fake = super::vm_stub::VmExecStub::on_path();
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var("XDG_CONFIG_HOME", root.path());
    std::env::remove_var("WRQ_URL");
    std::env::set_var("WRQ_RUNNER_CONTAINER", "wrq-runner");
    let reply = serde_json::to_string(&wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        image_plan: Some(wrq_runner::ImagePrunePreview {
            text: "report\n".into(),
            ..Default::default()
        }),
        ..Default::default()
    })
    .unwrap();
    fake.vm_response("wrq-runner", "images-clean-job", &reply);
    fake.vm_response(
        "wrq-runner",
        "images-apply-job-clean",
        &format!("wrq: Finished batch 1/1\n{reply}"),
    );
    for (yes, engine_quiescent) in [(false, false), (true, false), (false, true), (true, true)] {
        let command = crate::cli::Command::Images {
            command: crate::cli::ImagesCommand::CleanJobImages {
                yes,
                engine_quiescent,
                min_age: None,
            },
        };
        let mut out = Vec::new();
        assert_eq!(
            crate::client::execute_with_stop(
                &command,
                &mut out,
                &std::sync::atomic::AtomicBool::new(false)
            )
            .unwrap(),
            0
        );
        assert_eq!(out, b"report\n");
    }
    fake.vm_response(
        "wrq-runner",
        "images-apply-job-clean",
        "wrq: Finished batch 1/2\n",
    );
    let error =
        crate::transport::image_cleanup(&wrq_manager::Request::new("images-apply-job-clean"))
            .unwrap_err()
            .to_string();
    assert!(
        error.contains("outcome unknown")
            && error.contains("keep the queue held")
            && error.contains("not retrying")
    );
    let requests: Vec<wrq_manager::Request> = fake
        .vm_requests()
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        requests.iter().map(|r| r.verb.as_str()).collect::<Vec<_>>(),
        [
            "images-clean-job",
            "images-clean-job",
            "images-clean-job",
            "images-apply-job-clean",
            "images-apply-job-clean"
        ]
    );
    assert!(requests[3].engine_quiescent);
    let refusal = serde_json::to_string(&wrq_manager::Response {
        version: wrq_core::PROTOCOL_VERSION,
        error: Some("hold the queue first".into()),
        code: 64,
        ..Default::default()
    })
    .unwrap();
    fake.vm_response("wrq-runner", "images-apply-job-clean", &refusal);
    let error =
        crate::transport::image_cleanup(&wrq_manager::Request::new("images-apply-job-clean"))
            .unwrap_err();
    assert_eq!(
        error
            .downcast_ref::<crate::transport::RemoteFault>()
            .unwrap()
            .code,
        64
    );
}

#[test]
fn unavailable_managed_preview_still_prints_read_only_inventory() {
    let mut output = Vec::new();
    let result = crate::client::images_prune_inventory_with(
        false,
        false,
        &mut output,
        || {
            Err(crate::transport::RemoteFault {
                code: 2,
                message: "error: image retention metadata is not recorded yet".into(),
            }
            .into())
        },
        || {
            Ok(wrq_manager::Response {
                image_inventory: Some("unlabelled wrq-old age=1s\n".into()),
                ..Default::default()
            })
        },
    )
    .unwrap();
    assert_eq!(result, 2);
    assert!(String::from_utf8(output)
        .unwrap()
        .contains("unlabelled wrq-old"));
}

#[test]
fn image_inventory_json_is_one_document_and_yes_never_calls_inventory() {
    let mut output = Vec::new();
    let code = crate::client::images_prune_inventory_with(
        false,
        true,
        &mut output,
        || {
            Ok(wrq_manager::Response {
                image_plan: Some(wrq_runner::ImagePrunePreview {
                    text: "managed\n".into(),
                    would_remove: 0,
                    keep: 1,
                    bytes: 0,
                }),
                ..Default::default()
            })
        },
        || {
            Ok(wrq_manager::Response {
                image_inventory: Some("dangling one age=1s size=0B\n".into()),
                ..Default::default()
            })
        },
    )
    .unwrap();
    assert_eq!(code, 0);
    let value: serde_json::Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(value["managed"]["keep"], 1);
    assert!(value["inventory"].as_str().unwrap().contains("dangling"));
    assert_eq!(
        crate::client::images_prune_inventory_with(
            true,
            false,
            &mut Vec::new(),
            || panic!("managed called"),
            || panic!("inventory called")
        )
        .unwrap(),
        2
    );
}

#[test]
fn pool_dry_run_reports_unsupported_runner_operations() {
    for plan_fails in [true, false] {
        let error = crate::client::images_prune_inventory_with(
            false,
            false,
            &mut Vec::new(),
            || {
                if plan_fails {
                    Err(anyhow::anyhow!("unsupported: runner image plan: host 1"))
                } else {
                    Ok(wrq_manager::Response {
                        image_plan: Some(wrq_runner::ImagePrunePreview {
                            text: String::new(),
                            would_remove: 0,
                            keep: 0,
                            bytes: 0,
                        }),
                        ..Default::default()
                    })
                }
            },
            || Err(anyhow::anyhow!("unsupported: runner inventory: host 1")),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("unsupported") && error.contains("host 1"),
            "{error}"
        );
    }
}

#[test]
fn without_yes_nothing_is_removed() {
    let mut output = Vec::new();
    let result = crate::client::adoption_with(false, false, 86400, false, &mut output, |request| {
        assert_eq!(request.verb, "images-inventory");
        Ok(wrq_manager::Response {
            image_inventory: Some("would remove one\n".into()),
            ..Default::default()
        })
    })
    .unwrap();
    assert_eq!(result, 0);
    assert!(String::from_utf8(output).unwrap().contains("would remove"));
}

#[test]
fn an_older_runner_without_the_operation_is_reported_as_unsupported() {
    let error = crate::client::adoption_with(true, false, 86400, false, &mut Vec::new(), |_| {
        Err(crate::transport::RemoteFault {
            code: 64,
            message: "unknown vm verb images-adopt-host".into(),
        }
        .into())
    })
    .unwrap_err();
    assert!(error.to_string().contains("unsupported"));
}

#[test]
fn dangling_flag_is_sent_with_adoption_policy() {
    let mut output = Vec::new();
    crate::client::adoption_with(true, false, 3600, true, &mut output, |request| {
        assert_eq!(request.verb, "images-adopt-host");
        assert_eq!(request.min_age_s, Some(3600));
        assert!(request.dangling);
        Ok(wrq_manager::Response {
            adopt_report: Some(wrq_runner::AdoptReport::default()),
            ..Default::default()
        })
    })
    .unwrap();
}

#[test]
fn adoption_renders_reports_and_errors() {
    let report = || wrq_runner::AdoptReport {
        removed: vec!["one".into()],
        skipped: vec![("two".into(), "used".into())],
        failed: vec![("three".into(), "failed".into())],
    };
    for json in [false, true] {
        let mut out = Vec::new();
        let code = crate::client::adoption_with(true, json, 0, false, &mut out, |_| {
            Ok(wrq_manager::Response {
                adopt_report: Some(report()),
                ..Default::default()
            })
        })
        .unwrap();
        assert_eq!(code, 1);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("one") && text.contains("two") && text.contains("three"));
    }
    let mut out = Vec::new();
    crate::client::adoption_with(false, true, 0, false, &mut out, |_| {
        Ok(wrq_manager::Response {
            image_inventory: Some("preview".into()),
            ..Default::default()
        })
    })
    .unwrap();
    assert_eq!(serde_json::from_slice::<String>(&out).unwrap(), "preview");
    for yes in [true, false] {
        crate::client::adoption_with(yes, false, 0, false, &mut Vec::new(), |_| {
            Ok(wrq_manager::Response::default())
        })
        .unwrap_err();
    }
    let error = crate::client::adoption_with(true, false, 0, false, &mut Vec::new(), |_| {
        Err(anyhow::anyhow!("unavailable"))
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "unavailable");
}

#[test]
fn dispatch_refuses_confirmed_image_pruning() {
    use crate::cli::{Command, ImagesCommand};
    let command = Command::Images {
        command: ImagesCommand::Prune {
            host: None,
            dry_run: false,
            json: false,
            yes: true,
            adopt_unlabelled: false,
            base_images: false,
            min_age: 86400,
            dangling: false,
            preview_file: None,
            from_preview: None,
            clear_fence: None,
            clear_intake: None,
        },
    };
    assert_eq!(
        crate::client::execute_with_stop(
            &command,
            &mut Vec::new(),
            &std::sync::atomic::AtomicBool::new(true)
        )
        .unwrap(),
        2
    );
}
