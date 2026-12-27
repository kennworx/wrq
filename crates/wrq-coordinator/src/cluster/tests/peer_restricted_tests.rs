//! Gate tests for P6 restricted peer intake, one-way per-receiver cutover, sandbox host
//! eligibility, strict data-only Compose YAML validation, and refusal sanitization.

use crate::{
    peer_blob::{sha256_bytes, PeerBlobRegistry},
    peer_executor::{
        select_steal_candidate, select_steal_candidate_for_sandbox, PeerExecutorState,
    },
    peer_restricted::{
        validate_restricted_offer, PeerIntakeMode, RestrictedIntakePolicy, MAX_RESTRICTED_ARGS,
        MAX_RESTRICTED_COMPOSE_BYTES, MAX_RESTRICTED_ENV_VARS, MAX_RESTRICTED_STRING_LEN,
        MAX_RESTRICTED_VOLUMES,
    },
    pool_config::{load_configured_pool, StealConfig},
};
use iroh_base::SecretKey;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};
use tempfile::TempDir;
use wrq_api::{
    peer::types::{
        Attempt, Grant, Kind as PeerKind, Offer, Outcome as PeerOutcome, Reason as PeerReason,
        SourceFacts,
    },
    types::{PeerQueueEntry, PeerQueueView},
};
use wrq_core::{HostConfig, JobKind, Ledger, Pool, PoolHost};

const APPROVED_IMAGE: &str = "mirror.gcr.io/library/alpine@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn test_policy() -> RestrictedIntakePolicy {
    let mut approved_images = BTreeMap::new();
    approved_images.insert(
        "linux/amd64".to_owned(),
        BTreeSet::from([APPROVED_IMAGE.to_owned()]),
    );
    RestrictedIntakePolicy {
        approved_images,
        sandbox_hosts: BTreeSet::from(["sandbox-1".to_owned()]),
        max_cpus: 4,
        max_memory_mib: 4096,
        max_timeout_secs: 600,
    }
}

fn valid_compose() -> String {
    format!(
        concat!(
            "services:\n",
            "  job:\n",
            "    image: \"{img}\"\n",
            "    command:\n",
            "      - /usr/bin/env\n",
            "      - --\n",
            "      - test\n",
            "    environment:\n",
            "      RUST_BACKTRACE: \"1\"\n",
            "      MODE: \"ci\"\n",
            "    volumes:\n",
            "      - type: volume\n",
            "        source: work_dir\n",
            "        target: /scratch/work_dir\n",
            "volumes:\n",
            "  work_dir: {{}}\n",
        ),
        img = APPROVED_IMAGE
    )
}

fn make_offer(claim_id: &str, attempt_id: &str) -> Offer {
    Offer {
        attempt: Attempt {
            attempt_id: attempt_id.into(),
            lease_id: "lease-1".into(),
        },
        grant: Grant {
            sequence: 1,
            expires_at_ms: 60_000,
        },
        claim_id: Some(claim_id.into()),
        kind: PeerKind::Container,
        size: None,
        platform: "linux/amd64".into(),
        cpus: 2,
        memory_mib: 2048,
        source: SourceFacts {
            project_selector: "sel-p".into(),
            job_selector: "sel-j".into(),
            privileged: false,
            forge: None,
        },
        archive_hash: sha256_bytes(b"restricted-archive"),
    }
}

fn two_host_pool() -> Pool {
    let cfg = HostConfig::parse(
        "[cpus]\ntla=[]\ngeneral=[0,1,2,3]\n[memory]\ntotal='8GiB'\nreserve='1GiB'\n",
    )
    .unwrap();
    let ordinary = PoolHost {
        name: "ordinary-1".into(),
        context: "c1".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        accept: None,
        ledger: Ledger::new(cfg.clone()),
        volumes: BTreeSet::new(),
        available: true,
    };
    let sandbox = PoolHost {
        name: "sandbox-1".into(),
        context: "c2".into(),
        container: "wrq-runner".into(),
        platform: "linux/amd64".into(),
        kinds: vec![JobKind::Container],
        accept: None,
        ledger: Ledger::new(cfg),
        volumes: BTreeSet::new(),
        available: true,
    };
    Pool::new(vec![ordinary, sandbox], 100).unwrap()
}

fn peer_view(peer_id: &str, entry_id: &str) -> PeerQueueView {
    PeerQueueView {
        peer_id: peer_id.into(),
        peer_name: "friend".into(),
        stale: false,
        last_fresh_ms: 1_000,
        entries: vec![PeerQueueEntry {
            entry_id: entry_id.into(),
            project: "https://github.com/martynovs/wrq".into(),
            job_name: "gate".into(),
            branch: Some("main".into()),
            kind: "container".into(),
            platform: "linux/amd64".into(),
            cpus: 2,
            memory_mib: 2048,
            timeout_secs: 300,
            wait_secs: 45,
        }],
    }
}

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
    stale_offer.grant.expires_at_ms = 20_000;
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

#[test]
fn restricted_compose_validator_rejects_every_disallowed_shape_and_sanitizes_refusals() {
    let policy = test_policy();
    let offer = make_offer("c1", "a1");

    // Valid offer passes.
    let ok = validate_restricted_offer(
        &offer,
        "sandbox-1",
        300,
        valid_compose().as_bytes(),
        &policy,
    )
    .unwrap();
    assert_eq!(ok.cpus, 2);

    // Kind, privileged, sandbox host, and quota checks.
    let mut tla_offer = offer.clone();
    tla_offer.kind = PeerKind::Tla;
    assert_eq!(
        validate_restricted_offer(
            &tla_offer,
            "sandbox-1",
            300,
            valid_compose().as_bytes(),
            &policy
        )
        .unwrap_err()
        .field,
        "kind"
    );
    let mut priv_offer = offer.clone();
    priv_offer.source.privileged = true;
    assert_eq!(
        validate_restricted_offer(
            &priv_offer,
            "sandbox-1",
            300,
            valid_compose().as_bytes(),
            &policy
        )
        .unwrap_err()
        .field,
        "source.privileged"
    );
    assert_eq!(
        validate_restricted_offer(
            &offer,
            "ordinary-1",
            300,
            valid_compose().as_bytes(),
            &policy
        )
        .unwrap_err()
        .field,
        "host"
    );
    let mut big_cpu = offer.clone();
    big_cpu.cpus = 99;
    assert_eq!(
        validate_restricted_offer(
            &big_cpu,
            "sandbox-1",
            300,
            valid_compose().as_bytes(),
            &policy
        )
        .unwrap_err()
        .field,
        "cpus"
    );
    let mut big_mem = offer.clone();
    big_mem.memory_mib = 999_999;
    assert_eq!(
        validate_restricted_offer(
            &big_mem,
            "sandbox-1",
            300,
            valid_compose().as_bytes(),
            &policy
        )
        .unwrap_err()
        .field,
        "memory"
    );
    assert_eq!(
        validate_restricted_offer(&offer, "sandbox-1", 0, valid_compose().as_bytes(), &policy)
            .unwrap_err()
            .field,
        "timeout"
    );
    assert_eq!(
        validate_restricted_offer(
            &offer,
            "sandbox-1",
            9999,
            valid_compose().as_bytes(),
            &policy
        )
        .unwrap_err()
        .field,
        "timeout"
    );

    // Document-level safety: empty, oversized, non-UTF8, control bytes, multi-doc, anchors/aliases/tags/merges.
    assert!(validate_restricted_offer(&offer, "sandbox-1", 300, b"", &policy).is_err());
    let oversized = vec![b'a'; MAX_RESTRICTED_COMPOSE_BYTES + 1];
    assert!(validate_restricted_offer(&offer, "sandbox-1", 300, &oversized, &policy).is_err());
    assert!(validate_restricted_offer(&offer, "sandbox-1", 300, &[0xff, 0xfe], &policy).is_err());
    assert!(
        validate_restricted_offer(&offer, "sandbox-1", 300, b"services:\x00\n", &policy).is_err()
    );

    let bad_docs = [
        // Multi-document stream
        format!("---\n{}---\nservices:\n  job:\n    image: x\n", valid_compose()),
        format!("{}...\nservices:\n  job:\n    image: x\n", valid_compose()),
        // Anchor, alias, tag, merge
        format!("services:\n  job: &anchor\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n"),
        format!("services:\n  job:\n    image: *alias\n    command: [\"/bin/true\"]\n"),
        format!("services:\n  job:\n    image: !!str \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n"),
        format!("services:\n  job:\n    <<: {{}}\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n"),
        // Unknown top-level key & duplicate top-level key
        format!("include:\n  - other.yml\n{}", valid_compose()),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\nservices:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n"),
        // Missing services / sidecar / duplicate service / missing job
        "volumes:\n  a: {}\n".to_owned(),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n  sidecar:\n    image: \"{APPROVED_IMAGE}\"\n"),
        "services: {}\n".to_owned(),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n"),
        // Missing image / missing command / duplicate service field
        "services:\n  job:\n    command: [\"/bin/true\"]\n".to_owned(),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n"),
        // Image rules: interpolation, tag-only, unapproved digest
        "services:\n  job:\n    image: \"${IMG}\"\n    command: [\"/bin/true\"]\n".to_owned(),
        "services:\n  job:\n    image: \"mirror.gcr.io/library/alpine:latest\"\n    command: [\"/bin/true\"]\n".to_owned(),
        "services:\n  job:\n    image: \"mirror.gcr.io/library/alpine@sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\"\n    command: [\"/bin/true\"]\n".to_owned(),
        // Command rules: empty, relative, interpolation, too long
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: []\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"sh\", \"-c\", \"true\"]\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/echo\", \"${{SECRET_TOKEN}}\"]\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/echo\", \"{}\"]\n", "x".repeat(MAX_RESTRICTED_STRING_LEN + 1)),
        // Environment rules: invalid name, interpolation, unset/null, duplicate key, too long
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment:\n      1BAD: \"v\"\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment:\n      FOO: \"$BAR\"\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment:\n      FOO: null\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment:\n      FOO: \"a\"\n      FOO: \"b\"\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment:\n      FOO: \"{}\"\n", "y".repeat(MAX_RESTRICTED_STRING_LEN + 1)),
        // Volume rules: non-empty top-level, duplicate top-level, bad name, wrong type, undeclared,
        // mounted twice, bad target, duplicate target, unused declared, unknown mount key, missing mount field
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\nvolumes:\n  work:\n    external: true\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\nvolumes:\n  work: {{}}\n  work: {{}}\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\nvolumes:\n  bad/name: {{}}\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    volumes:\n      - type: bind\n        source: work\n        target: /scratch/work\nvolumes:\n  work: {{}}\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    volumes:\n      - type: volume\n        source: undeclared\n        target: /scratch/work\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    volumes:\n      - type: volume\n        source: work\n        target: /scratch/a\n      - type: volume\n        source: work\n        target: /scratch/b\nvolumes:\n  work: {{}}\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    volumes:\n      - type: volume\n        source: work\n        target: /etc/passwd\nvolumes:\n  work: {{}}\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    volumes:\n      - type: volume\n        source: a\n        target: /scratch/same\n      - type: volume\n        source: b\n        target: /scratch/same\nvolumes:\n  a: {{}}\n  b: {{}}\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\nvolumes:\n  unused: {{}}\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    volumes:\n      - type: volume\n        source: work\n        target: /scratch/work\n        read_only: false\nvolumes:\n  work: {{}}\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    volumes:\n      - type: volume\n        source: work\nvolumes:\n  work: {{}}\n"),
        // Missing mount type/source, duplicate mount key, non-map mount/env/volumes, column-0 anchor,
        // and image whitespace / missing slash.
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    volumes:\n      - source: work\n        target: /scratch/work\nvolumes:\n  work: {{}}\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    volumes:\n      - type: volume\n        target: /scratch/work\nvolumes:\n  work: {{}}\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    volumes:\n      - type: volume\n        type: volume\n        source: work\n        target: /scratch/work\nvolumes:\n  work: {{}}\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    volumes:\n      - \"not-a-map\"\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    volumes: \"not-a-seq\"\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\nvolumes: [\"not-a-map\"]\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\nvolumes:\n  work: \"not-a-map\"\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment: [\"A=1\"]\n"),
        format!("&col0\nservices:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n"),
        "services:\n  job:\n    image: \"mirror.gcr.io/a b@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\n    command: [\"/bin/true\"]\n".to_owned(),
        "services:\n  job:\n    image: \"alpine@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"\n    command: [\"/bin/true\"]\n".to_owned(),
        // Bare CR, multi-line quoted string parity flip, --- inline anchor, tab marker,
        // double-quoted control-char escapes, and || delimiter injection.
        format!("# comment\rservices:\r  job: &a\r    image: \"{APPROVED_IMAGE}\"\r    command: [\"/bin/true\"]\r"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment:\n      A: \"x\n\"\n      B: &a \"v\"\n"),
        format!("--- &root {{services: {{job: {{image: \"{APPROVED_IMAGE}\", command: [\"/bin/true\"]}}}}}}\n"),
        format!("---\t\n{}...\textra\n", valid_compose()),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\", \"\\u0000\"]\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment:\n      A: \"\\u001b\"\n"),
        format!("bad||injected: 1\n{}", valid_compose()),
        // Plain-scalar quote parity flip, Unicode LS/PS/BOM, and serde type-mismatch || leak.
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\", x\", &anc \"hi\", *anc, a\"]\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\", hello \"world, &anc \"hi\", *anc, a \"b]\n"),
        format!("# comment\u{2028}services:\u{2028}  job: &a\u{2028}    image: \"{APPROVED_IMAGE}\"\u{2028}    command: [\"/bin/true\"]\n"),
        format!("# comment\u{2029}services:\u{2029}  job:\u{2029}    image: \"{APPROVED_IMAGE}\"\u{2029}    command: [\"/bin/true\"]\n"),
        format!("\u{FEFF}&root {{services: {{job: {{image: \"{APPROVED_IMAGE}\", command: [\"/bin/true\"]}}}}}}\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: \"SECRET_TOKEN||injected_rule\"\n"),
        // Block-context plain-scalar quote parity flips (a, "b / a["b / a:]"b).
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment:\n      a, \"b: &x \"v\"\n      c, \"d: *x # \"\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment:\n      a[\"b: &x \"v\"\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment:\n      a:]\"b: !!str \"v\"\n"),
        // Multiline flow plain-scalar continuation starting with quote, JSON-style `:`, and `?` key.
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\", hello\n      \"world, &anc \"hi\", hello2\n      \"world2, *anc, \"x\"]\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment: {{\"A\":\"x,\",B: &anc \"v,\",C: *anc,D: \"y\"}}\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment: {{'A':'x,',B: &anc 'v,',C: *anc,D: 'y'}}\n"),
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment: {{? \"A,\": &anc \"v,\", ? B: *anc, C: \"y\"}}\n"),
        // Syntax error
        "services: [\n".to_owned(),
    ];

    for doc in &bad_docs {
        let err = validate_restricted_offer(&offer, "sandbox-1", 300, doc.as_bytes(), &policy)
            .expect_err(&format!("expected refusal for:\n{doc}"));
        // Refusal must never echo secret arg/env values or injected delimiters.
        assert!(!err.message().contains("SECRET_TOKEN"));
        assert!(!err.field.contains("injected"));
    }

    // Verify YAML smuggling cases are rejected specifically by scan_yaml_safety (not downstream).
    let scanner_cases = [
        (
            format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment:\n      a, \"b: &x \"v\"\n      c, \"d: *x # \"\n"),
            "YAML anchors are not allowed",
        ),
        (
            format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment:\n      a[\"b: &x \"v\"\n"),
            "YAML anchors are not allowed",
        ),
        (
            format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment:\n      a:]\"b: !!str \"v\"\n"),
            "YAML explicit tags are not allowed",
        ),
        (
            format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment: {{? \"A,\": &anc \"v,\", ? B: *anc, C: \"y\"}}\n"),
            "YAML anchors are not allowed",
        ),
        (
            format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment: {{\"A\":\"x,\",B: &anc \"v,\",C: *anc,D: \"y\"}}\n"),
            "YAML anchors are not allowed",
        ),
    ];
    for (doc, expected_rule) in &scanner_cases {
        let err = validate_restricted_offer(&offer, "sandbox-1", 300, doc.as_bytes(), &policy)
            .unwrap_err();
        assert_eq!(err.rule, *expected_rule);
    }

    // Oversized environment variable key is rejected.
    let long_env_key = format!(
        "services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment:\n      {}: \"v\"\n",
        "A".repeat(129)
    );
    assert_eq!(
        validate_restricted_offer(&offer, "sandbox-1", 300, long_env_key.as_bytes(), &policy)
            .unwrap_err()
            .field,
        "services.job.environment"
    );

    // Count bounds: too many args, too many env vars, too many volumes.
    let many_args: String = (0..=MAX_RESTRICTED_ARGS)
        .map(|i| format!("      - \"/a{i}\"\n"))
        .collect();
    let many_args_doc =
        format!("services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command:\n{many_args}");
    assert!(
        validate_restricted_offer(&offer, "sandbox-1", 300, many_args_doc.as_bytes(), &policy)
            .is_err()
    );

    let many_env: String = (0..=MAX_RESTRICTED_ENV_VARS)
        .map(|i| format!("      K{i}: \"v\"\n"))
        .collect();
    let many_env_doc = format!(
        "services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\n    environment:\n{many_env}"
    );
    assert!(
        validate_restricted_offer(&offer, "sandbox-1", 300, many_env_doc.as_bytes(), &policy)
            .is_err()
    );

    let many_vols: String = (0..=MAX_RESTRICTED_VOLUMES)
        .map(|i| format!("  v{i}: {{}}\n"))
        .collect();
    let many_vols_doc = format!(
        "services:\n  job:\n    image: \"{APPROVED_IMAGE}\"\n    command: [\"/bin/true\"]\nvolumes:\n{many_vols}"
    );
    assert!(
        validate_restricted_offer(&offer, "sandbox-1", 300, many_vols_doc.as_bytes(), &policy)
            .is_err()
    );

    // Quoted strings containing &, *, !, << and comments are allowed as literal data.
    let quoted_doc = format!(
        concat!(
            "# leading comment\n",
            "---\n",
            "services:\n",
            "  job:\n",
            "    image: \"{img}\"\n",
            "    command:\n",
            "      - /bin/echo\n",
            "      - foo&bar\n",
            "      - \"&not-anchor \\\"*not-alias\\\" !not-tag\"\n",
            "      - 'it''s << literal'\n",
            "    environment:\n",
            "      TRAILING_DOLLAR: \"cost-5$\"\n",
            "      DIGIT_DOLLAR: \"$1\"\n",
            "...\n",
        ),
        img = APPROVED_IMAGE
    );
    let parsed_quoted =
        validate_restricted_offer(&offer, "sandbox-1", 300, quoted_doc.as_bytes(), &policy)
            .unwrap();
    assert_eq!(parsed_quoted.command.len(), 4);
}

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
