#[test]
fn one_way_cutover_requires_drain_blocks_ordinary_path_and_pins_sandbox_hosts() {
    let mut pool = two_host_pool();
    let steal_cfg = StealConfig::default();
    let policy = test_policy();
    let owner = SecretKey::generate().public();
    let views = vec![peer_view(&owner.to_string(), "e-1")];
    let mut exec = PeerExecutorState::new("mgr-recv");

    // Before cutover, handle_restricted_offer is refused.
    let pre_offer = make_offer("c-0", "att-0");
    assert!(exec
        .handle_restricted_offer(
            owner,
            &pre_offer,
            valid_compose().as_bytes(),
            &policy,
            10_000
        )
        .is_err());

    // Reserve and accept an ordinary peer attempt before cutover.
    let cand = select_steal_candidate(&pool, &views, &steal_cfg, &exec, 0).unwrap();
    exec.reserve_placeholder(&mut pool, &steal_cfg, &cand, "ph-ord")
        .unwrap();
    exec.mark_claimed("ph-ord", "c-ord", 10_000).unwrap();
    let ord_offer = make_offer("c-ord", "att-ord");
    exec.handle_offer(owner, &ord_offer, 10_000).unwrap();

    // Cutover MUST fail while ordinary attempt/placeholder is still active.
    assert!(exec.cut_over_to_restricted().is_err());
    assert_eq!(exec.intake_mode(), PeerIntakeMode::Ordinary);

    // Finish ordinary attempt and confirm cleanup so ordinary work is drained.
    let blobs = PeerBlobRegistry::new();
    exec.begin_fetching(owner, &ord_offer.attempt, 11_000)
        .unwrap();
    exec.begin_running(owner, &ord_offer.attempt, 12_000)
        .unwrap();
    exec.finish_and_retain(
        &mut pool,
        &blobs,
        owner,
        &ord_offer.attempt,
        PeerOutcome::Passed,
        Some(0),
        None,
        15_000,
    )
    .unwrap();

    // Now cutover succeeds and is idempotent.
    exec.cut_over_to_restricted().unwrap();
    assert_eq!(exec.intake_mode(), PeerIntakeMode::Restricted);
    exec.cut_over_to_restricted().unwrap();

    // Post-cutover: ordinary selector returns None; sandbox selector picks ONLY sandbox-1.
    let views2 = vec![peer_view(&owner.to_string(), "e-2")];
    assert!(select_steal_candidate(&pool, &views2, &steal_cfg, &exec, 0).is_none());
    let sb_cand = select_steal_candidate_for_sandbox(
        &pool,
        &views2,
        &steal_cfg,
        &exec,
        &policy.sandbox_hosts,
        0,
    )
    .unwrap();
    assert_eq!(sb_cand.host, "sandbox-1");

    // Reserve + claim on sandbox-1.
    exec.reserve_placeholder(&mut pool, &steal_cfg, &sb_cand, "ph-sb")
        .unwrap();
    exec.mark_claimed("ph-sb", "c-sb", 20_000).unwrap();

    // Ordinary handle_offer MUST refuse post-cutover and NEVER fall back to ordinary admission!
    let sb_offer = make_offer("c-sb", "att-sb");
    let ord_err = exec.handle_offer(owner, &sb_offer, 20_000).unwrap_err();
    assert_eq!(ord_err.reason, PeerReason::Policy);
    assert!(!exec
        .attempts
        .contains_key(&format!("{owner}:att-sb:lease-1")));

    // Non-conforming restricted offer is refused with field+rule and recorded as definitive refusal.
    let bad_compose = format!(
        "services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/sh\"]\n    privileged: true\n"
    );
    let (detail, restricted) = exec
        .handle_restricted_offer(owner, &sb_offer, bad_compose.as_bytes(), &policy, 20_000)
        .unwrap_err();
    assert_eq!(detail.reason, PeerReason::Policy);
    assert_eq!(detail.decision_grant, Some(sb_offer.grant.clone()));
    let restricted = restricted.unwrap();
    assert_eq!(restricted.field, "services.job.privileged");
    assert!(restricted.message().contains("services.job.privileged"));
    assert!(format!("{restricted}").contains("field not allowed"));

    // Replaying the refused attempt returns the recorded definitive refusal (no fallback!).
    let (replay_detail, _) = exec
        .handle_restricted_offer(
            owner,
            &sb_offer,
            valid_compose().as_bytes(),
            &policy,
            20_001,
        )
        .unwrap_err();
    assert_eq!(replay_detail.reason, PeerReason::Policy);
    assert_eq!(replay_detail.decision_grant, Some(sb_offer.grant));

    // A fresh conforming offer on sandbox-1 succeeds and binds CheckedRestrictedJob durably!
    let good_offer = make_offer("c-sb", "att-sb-ok");
    let accepted = exec
        .handle_restricted_offer(
            owner,
            &good_offer,
            valid_compose().as_bytes(),
            &policy,
            20_002,
        )
        .unwrap();
    assert_eq!(accepted.grant, good_offer.grant);
    let rec = &exec.attempts[&format!("{owner}:att-sb-ok:lease-1")];
    let checked = rec.restricted_job.as_ref().unwrap();
    assert_eq!(checked.image, APPROVED_IMAGE);
    assert_eq!(checked.command, vec!["/usr/bin/env", "--", "test"]);
    assert_eq!(
        checked.environment.get("MODE").map(String::as_str),
        Some("ci")
    );
    assert_eq!(checked.scratch_mounts.len(), 1);
    assert_eq!(checked.scratch_mounts[0].target, "/scratch/work_dir");

    // Replaying the accepted offer is idempotent.
    let replayed = exec
        .handle_restricted_offer(
            owner,
            &good_offer,
            valid_compose().as_bytes(),
            &policy,
            20_003,
        )
        .unwrap();
    assert_eq!(replayed.grant, good_offer.grant);

    // Unsolicited or stale-lease restricted offer is refused cleanly.
    let unsolicited = make_offer("unknown-claim", "att-unsol");
    let (unsol_err, _) = exec
        .handle_restricted_offer(
            owner,
            &unsolicited,
            valid_compose().as_bytes(),
            &policy,
            20_004,
        )
        .unwrap_err();
    assert_eq!(unsol_err.reason, PeerReason::Policy);

    let views3 = vec![peer_view(&owner.to_string(), "e-3")];
    let sb_cand3 = select_steal_candidate_for_sandbox(
        &pool,
        &views3,
        &steal_cfg,
        &exec,
        &policy.sandbox_hosts,
        0,
    )
    .unwrap();
    exec.reserve_placeholder(&mut pool, &steal_cfg, &sb_cand3, "ph-sb3")
        .unwrap();
    exec.mark_claimed("ph-sb3", "c-sb3", 20_000).unwrap();
    let mut stale_offer = make_offer("c-sb3", "att-stale");
    stale_offer.grant.expires_at = wrq_core::UnixMillis::from_millis(20_000).to_utc_text().unwrap();
    let (stale_err, _) = exec
        .handle_restricted_offer(
            owner,
            &stale_offer,
            valid_compose().as_bytes(),
            &policy,
            20_000,
        )
        .unwrap_err();
    assert_eq!(stale_err.reason, PeerReason::StaleLease);

    // Offer with mismatched platform fails validate_new_offer with definitive refusal.
    let mut bad_plat = make_offer("c-sb3", "att-plat");
    bad_plat.platform = "linux/arm64".into();
    let (plat_err, _) = exec
        .handle_restricted_offer(
            owner,
            &bad_plat,
            valid_compose().as_bytes(),
            &policy,
            20_000,
        )
        .unwrap_err();
    assert_eq!(plat_err.reason, PeerReason::Policy);
    assert!(plat_err.decision_grant.is_some());
}
