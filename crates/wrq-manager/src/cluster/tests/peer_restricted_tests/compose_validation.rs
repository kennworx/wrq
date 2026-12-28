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
