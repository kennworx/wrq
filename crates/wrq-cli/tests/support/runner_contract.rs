//! Parity between the generated contract and direct vm replies on Fake Docker.
use super::Fixture;
use wrq_api::runner::{
    client::{runner, Error},
    types,
};
use wrq_coordinator::RunnerExec;

fn client(fixture: &Fixture, host: &str) -> (runner::Client<RunnerExec>, tokio::runtime::Runtime) {
    let command = fixture.command(&[]);
    for (key, value) in command
        .get_envs()
        .filter_map(|(key, value)| Some((key, value?)))
    {
        std::env::set_var(key, value);
    }
    let transport = RunnerExec {
        context: host.into(),
        container: "wrq-runner".into(),
    };
    let api = runner::Client::new(transport, "http://runner.invalid");
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    (api, rt)
}

macro_rules! compare {
        ($fixture:ident, $api:ident, $rt:ident; $operation:ident, $verb:literal, $id:expr $(, $key:literal : $value:expr)*) => {{
            compare!($fixture, $api, $rt, "a"; $operation, $verb, $id $(, $key : $value)*)
        }};
        ($fixture:ident, $api:ident, $rt:ident, $host:expr; $operation:ident, $verb:literal, $id:expr $(, $key:literal : $value:expr)*) => {{
            let root = $fixture.root();
            let suffix = root.file_name().unwrap().to_string_lossy();
            let input = serde_json::json!({"version":wrq_core::PROTOCOL_VERSION,"verb":$verb,"id":$id,"after":0,
                "expected_host": format!("{}-{suffix}", $host) $(, $key:$value)*});
            let mut direct = $fixture.runner($host, &input);
            let body = serde_json::from_value(input).unwrap();
            let reply = $rt.block_on($api.$operation(runner::$operation::Request {body})).unwrap();
            let mut generated = serde_json::to_value(reply).unwrap();
            compare_reply($verb, &mut direct, &mut generated);
            direct
        }};
    }

fn compare_reply(verb: &str, direct: &mut serde_json::Value, generated: &mut serde_json::Value) {
    // These live readings can change between two consecutive calls.
    for wire in [&mut *direct, &mut *generated] {
        if verb == "runner-info" {
            for fs in wire["disk"].as_array_mut().unwrap() {
                let obj = fs.as_object_mut().unwrap();
                assert!(obj.remove("free_bytes").is_some());
                assert!(obj.remove("total_bytes").is_some());
            }
            wire.as_object_mut().unwrap().remove("cpu_pressure");
        }
        if let Some(inventory) = wire["image_inventory"].as_object_mut() {
            assert!(inventory.remove("now").is_some());
        }
    }
    // Typed per-endpoint replies expose only the fields defined for that endpoint, whereas direct
    // `RunnerReply` serializes the full superset struct (including fields like `safe_to_release`
    // or `claim_coverage` not projected onto every endpoint schema).
    if let (Some(gen_obj), Some(dir_obj)) = (generated.as_object(), direct.as_object_mut()) {
        dir_obj.retain(|key, _| gen_obj.contains_key(key));
    }
    assert_eq!(generated, direct, "{verb}");
}

#[test]
fn generated_runner_client_matches_direct_attempt_exec() {
    let fixture = Fixture::new();
    let (api, rt) = client(&fixture, "a");
    compare!(fixture, api, rt; info, "runner-info", "");
    compare!(fixture, api, rt; retain, "runner-retain", "");
    // Compare both representations of the same reply: even back-to-back calls sample different
    // ages, and the load itself can change when the runner takes another sample.
    let capture = fixture.root().join("cpu-load.json");
    std::env::set_var("WRQ_POOL_CAPTURE_CPU_LOAD", &capture);
    let root = fixture.root();
    let host = format!("a-{}", root.file_name().unwrap().to_string_lossy());
    let body = serde_json::from_value(serde_json::json!({
        "version": wrq_core::PROTOCOL_VERSION,
        "verb": "runner-cpu-load",
        "id": "",
        "after": 0,
        "expected_host": host,
    }))
    .unwrap();
    let reply = rt
        .block_on(api.cpu_load(runner::cpu_load::Request { body }))
        .unwrap();
    std::env::remove_var("WRQ_POOL_CAPTURE_CPU_LOAD");
    let mut raw: serde_json::Value =
        serde_json::from_slice(&std::fs::read(capture).unwrap()).unwrap();
    assert_eq!(raw["host"], host);
    assert!(raw["error"].is_null(), "{raw}");
    let mut typed = serde_json::to_value(reply).unwrap();
    compare_reply("runner-cpu-load", &mut raw, &mut typed);
    compare!(fixture, api, rt; start, "runner-start", "absent");
    compare!(fixture, api, rt; poll, "runner-poll", "absent");
    compare!(fixture, api, rt; recover, "runner-recover", "absent");
    compare!(fixture, api, rt; cancel, "runner-cancel", "absent");
    compare!(fixture, api, rt; pause, "runner-pause", "absent");
    compare!(fixture, api, rt; freeze, "runner-freeze", "absent");
    compare!(fixture, api, rt; unfreeze, "runner-unfreeze", "absent");
    let placement =
        serde_json::json!({"instance":"other", "generation":1, "cpus":[4], "lent":true});
    let typed: types::PlacementMove = serde_json::from_value(placement.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), placement);
    let moved = compare!(fixture, api, rt; move_cpuset, "runner-move-cpuset", "absent",
        "placement_move": placement);
    assert_error(&moved, "runner instance mismatch");
    compare!(fixture, api, rt; logs, "runner-logs", "absent");
    compare!(fixture, api, rt; log_check, "runner-log-check", "absent");
    compare!(fixture, api, rt; checkpoint, "runner-checkpoint", "absent");
}

#[test]
fn generated_runner_client_matches_a_completed_attempt() {
    let fixture = Fixture::new();
    fixture.job("echo contract-output");
    let id = fixture.submit();
    let output = fixture.command(&["wait", &id]).output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let job = fixture.status(&id);
    // The completed attempt lives on the chosen host; replay its already accepted start.
    let host = job.host.as_deref().unwrap().split_once('-').unwrap().0;
    let (api, rt) = client(&fixture, host);
    let start = compare!(fixture, api, rt, host; start, "runner-start", id,
        "job": job, "archive": "ignored on retransmission");
    assert!(start["attempt"].is_object(), "{start}");
    let settled = compare!(fixture, api, rt, host; recover, "runner-recover", id,
        "check_lent_create": true);
    assert_eq!(settled["lent_create_settled"], true, "{settled}");
    let logs = compare!(fixture, api, rt, host; logs, "runner-logs", id);
    assert!(
        logs["logs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line["text"] == "contract-output"),
        "{logs}"
    );
}

#[test]
fn generated_runner_client_matches_direct_image_exec() {
    let fixture = Fixture::new();
    let (api, rt) = client(&fixture, "a");
    let check = compare!(fixture, api, rt; image_check, "runner-image-check", "absent");
    assert_error(&check, "runner-image-check requires job");
    compare!(fixture, api, rt; claimed_start, "runner-claimed-start", "absent");
    let discard =
        compare!(fixture, api, rt; discard_image_claim, "runner-discard-image-claim", "absent");
    assert_error(&discard, "discard requires a prepared image claim token");
    compare!(fixture, api, rt; images_inventory, "runner-images-inventory", "images");
    compare!(fixture, api, rt; images_plan, "runner-images-plan", "images");
    let selected = ["missing-selected-image"];
    compare!(fixture, api, rt; adopt_unlabelled, "runner-adopt-unlabelled", "images", "image_ids": selected);
    let adoption = compare!(fixture, api, rt; adopt_unlabelled_host, "runner-adopt-unlabelled-host", "images", "image_ids": selected);
    assert_eq!(
        adoption["adopt_report"]["failed"][0][0], selected[0],
        "{adoption}"
    );
}

#[test]
fn generated_runner_client_matches_direct_image_fence_exec() {
    let fence = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var(
        "WRQ_IMAGE_FENCE_DIR",
        std::fs::canonicalize(fence.path()).unwrap(),
    );
    let fixture = Fixture::start_hosts(None, false, false);
    let (api, rt) = client(&fixture, "a");
    let Fixture { fake: docker, .. } = &fixture;
    docker.images(
        (0..4).map(|i| {
            let pin = i.to_string();
            let labels = [
                ("wrq.managed", "true"),
                ("wrq.component", "job-base-image"),
                ("wrq.pin", &pin),
                ("wrq.created", &pin),
            ];
            (
                format!("localhost/contract:{pin}"),
                labels.map(|(k, v)| (k.into(), v.into())).into(),
            )
        }),
        &fixture.root().join("bin"),
    );
    let oldest = "localhost/contract:0";
    let plan = compare!(fixture, api, rt; images_base_plan, "runner-images-base-plan", "images");
    assert_eq!(plan["image_plan"]["would_remove"], 1, "{plan}");
    let selection =
        compare!(fixture, api, rt; images_base_select, "runner-images-base-select", "images");
    assert_eq!(
        selection["image_ids"],
        serde_json::json!([oldest]),
        "{selection}"
    );
    let page = compare!(fixture, api, rt; images_base_select, "runner-images-base-select", "images", "image_ids": [oldest]);
    assert!(page["image_ids"].is_null(), "{page}");

    let apply = compare!(fixture, api, rt; images_base_apply, "runner-images-base-apply", "batch");
    assert_error(&apply, "invalid base image batch");
    let ack = compare!(fixture, api, rt; images_base_ack, "runner-images-base-ack", "batch", "image_ids": ["localhost/contract:0"]);
    assert_error(&ack, "no such base image fence");
    let clear = compare!(fixture, api, rt; images_base_clear, "runner-images-base-clear", "batch");
    assert_error(&clear, "no such base image fence");
    let intake = compare!(fixture, api, rt; images_base_clear_intake, "runner-images-base-clear-intake", "pool-absent");
    assert_error(&intake, "no such pool intake reservation");
}

#[test]
fn generated_runner_client_matches_image_reservation_exec() {
    let fence = tempfile::tempdir_in("../../tmp").unwrap();
    std::env::set_var(
        "WRQ_IMAGE_FENCE_DIR",
        std::fs::canonicalize(fence.path()).unwrap(),
    );
    // No coordinator calls should contend for the fixture's engine fence.
    let fixture = Fixture::start_hosts(None, false, false);
    let (api, rt) = client(&fixture, "a");
    let bind = compare!(fixture, api, rt; images_bind, "runner-images-bind", "attempt", "image_reservation": "epoch");
    let reserve = compare!(fixture, api, rt; images_reserve_bound, "runner-images-reserve-bound", "attempt", "image_reservation": "epoch");
    let release = compare!(fixture, api, rt; images_release_known, "runner-images-release-known", "attempt", "image_reservation": "epoch");
    for reply in [bind, reserve, release] {
        assert!(reply["error"].is_null(), "{reply}");
    }
    let closed = compare!(fixture, api, rt; images_reserve_bound, "runner-images-reserve-bound", "attempt", "image_reservation": "epoch");
    assert_error(&closed, "image reservation epoch closed");
    let check = compare!(fixture, api, rt; fenced_image_check, "runner-fenced-image-check", "attempt", "image_reservation": "epoch");
    let start = compare!(fixture, api, rt; fenced_start, "runner-fenced-start", "attempt", "image_reservation": "epoch");
    let claimed = compare!(fixture, api, rt; fenced_claimed_start, "runner-fenced-claimed-start", "attempt", "image_reservation": "epoch");
    for refusal in [check, start, claimed] {
        assert_error(&refusal, "image reservation is not live");
    }
}

fn assert_error(reply: &serde_json::Value, expected: &str) {
    assert!(
        reply["error"]
            .as_str()
            .is_some_and(|error| error.contains(expected)),
        "{reply}"
    );
}

#[test]
fn generated_runner_client_keeps_transport_errors_separate() {
    let fixture = Fixture::start(None, true);
    let (api, rt) = client(&fixture, "a");
    let body = |verb| {
        serde_json::from_value(serde_json::json!({
            "version": wrq_core::PROTOCOL_VERSION, "verb": verb, "id": "", "after": 0
        }))
        .unwrap()
    };
    let error = rt
        .block_on(api.info(runner::info::Request {
            body: body("runner-retain"),
        }))
        .unwrap_err();
    assert!(
        matches!(error, Error::Transport(error) if error.to_string().contains("route does not match"))
    );
    let offline = runner::Client::new(
        RunnerExec {
            context: "b".into(),
            container: "wrq-runner".into(),
        },
        "http://runner.invalid",
    );
    let error = rt
        .block_on(offline.info(runner::info::Request {
            body: body("runner-info"),
        }))
        .unwrap_err();
    assert!(
        matches!(error, Error::Transport(error) if error.to_string().contains("runner transport"))
    );
}
