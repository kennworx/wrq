use crate::{Engine, JobFile, Size, TlaPolicy};

#[test]
fn quint_requires_its_model_checking_inputs() {
    JobFile::parse("[jobs.q]\nkind='quint'").unwrap_err();
}

#[test]
fn quint_declaration_checks_expected_invariant() {
    let text = "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe','Witness']\nmust_fail='Witness'";
    let file = JobFile::parse(text).unwrap();
    let job = file.quint("q").unwrap().unwrap();
    assert_eq!(job.must_fail.as_deref(), Some("Witness"));
    JobFile::parse(&text.replace("must_fail='Witness'", "must_fail='Missing'")).unwrap_err();
    JobFile::parse(&text.replace("module='holder'", "module=''")).unwrap_err();
    JobFile::parse(&format!("{text}\ntemporal='Witness'")).unwrap_err();
    assert_eq!(
        job.checker_expectation(),
        crate::Expectation::Fail("q_inv_Witness".into())
    );
    let temporal = text.replace(
        "must_fail='Witness'",
        "temporal='Eventually'\nmust_fail='Eventually'",
    );
    let temporal_file = JobFile::parse(&temporal).unwrap();
    assert_eq!(
        temporal_file
            .quint("q")
            .unwrap()
            .unwrap()
            .checker_expectation(),
        crate::Expectation::Fail("q_temporalProps".into())
    );
    let passing = JobFile::parse(&text.replace("\nmust_fail='Witness'", "")).unwrap();
    assert_eq!(
        passing.quint("q").unwrap().unwrap().checker_expectation(),
        crate::Expectation::Pass
    );
}

#[test]
fn declarations_inherit_defaults_and_reject_invalid_fields() {
    let text = "[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs=['pass.cfg', {name='fail.cfg',size='big',engine='tlc',timeout='2h'}]\nsize='medium'\ntimeout='1h'\nextends=['../lib']\ntlc_opts=['-deadlock','-deadlock']";
    let file = JobFile::parse(text).unwrap();
    let job = file.tla("model").unwrap().unwrap();
    assert_eq!(job.spec, "Spec");
    assert_eq!(job.model_dir.to_str(), Some("."));
    assert_eq!(job.tlc_opts, ["-deadlock"]);
    assert_eq!(job.cfgs[0].name(), "pass.cfg");
    assert_eq!(job.cfgs[0].settings(job).0, Some(Size::Medium));
    assert_eq!(job.cfgs[0].settings(job).1, Engine::Tlx);
    assert!(job.cfgs[0].settings(job).3);
    assert_eq!(job.cfgs[1].name(), "fail.cfg");
    assert_eq!(job.cfgs[1].settings(job).0, Some(Size::Big));
    assert_eq!(job.cfgs[1].settings(job).1, Engine::Tlc);
    assert_eq!(
        job.cfgs[1].settings(job).2.unwrap().duration().as_secs(),
        7200
    );
    for bad in [
        text.replace("Spec", "bad-name"),
        text.replace(
            "['pass.cfg', {name='fail.cfg',size='big',engine='tlc',timeout='2h'}]",
            "[]",
        ),
        text.replace("-deadlock", "-simulate"),
        format!("{text}\nunknown=true"),
    ] {
        JobFile::parse(&bad).unwrap_err();
    }
    file.kind("absent").unwrap_err();
    file.tla("absent").unwrap_err();
    let file = JobFile::parse("[jobs.q]\nkind='quint'\nmodel='model.qnt'\nmodule='Model'\ninit='init'\nstep='step'\ninvariants=['Safe']").unwrap();
    assert_eq!(file.kind("q").unwrap(), crate::Kind::Quint);
    assert!(file.tla("q").unwrap().is_none());
    assert!(file.job("q").unwrap_err().to_string().contains("quint"));
}

#[test]
fn autosymmetry_parses_at_job_and_configuration_level() {
    let text = "[jobs.model]\nkind='tla'\nspec='Spec'\nautosymmetry=false\ncfgs=['Off.cfg',{name='On.cfg',engine='tlc',autosymmetry=true}]";
    let file = JobFile::parse(text).unwrap();
    let job = file.tla("model").unwrap().unwrap();
    assert!(!job.autosymmetry);
    assert!(!job.cfgs[0].settings(job).3);
    assert!(job.cfgs[1].settings(job).3);
    let text = text
        .replace("autosymmetry=true", "autosymmetry=false")
        .replace("autosymmetry=false\ncfgs", "autosymmetry=true\ncfgs")
        .replace("engine='tlc'", "engine='tlx'");
    let file = JobFile::parse(&text).unwrap();
    let job = file.tla("model").unwrap().unwrap();
    assert!(job.cfgs[0].settings(job).3);
    assert!(!job.cfgs[1].settings(job).3);
}

#[test]
fn autosymmetry_false_is_refused_with_tlc() {
    let base = "[jobs.model]\nkind='tla'\nspec='Spec'";
    for settings in [
        "engine='tlc'\nautosymmetry=false\ncfgs=['Spec.cfg']",
        "engine='tlc'\ncfgs=[{name='Spec.cfg',autosymmetry=false}]",
        "autosymmetry=false\ncfgs=[{name='Spec.cfg',engine='tlc'}]",
    ] {
        let error = JobFile::parse(&format!("{base}\n{settings}"))
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("autosymmetry") && error.contains("tlc"),
            "{error}"
        );
    }
}

#[test]
fn host_policy_defaults_and_identities() {
    let mut policy = TlaPolicy::default();
    assert!(policy.refuse_run);
    assert_eq!(policy.max_bytes, 16 * 1024 * 1024);
    assert_eq!(policy.max_entries, 2000);
    assert_eq!(policy.identity(Engine::Tlx), None);
    assert_eq!(policy.quint_identity(Engine::Tlx), None);
    assert_eq!(policy.identity(Engine::Tlc), None);
    policy.jar_version = Some("J".into());
    assert_eq!(policy.quint_identity(Engine::Tlc), None);
    policy.tlx_rev = Some(" abc \n".into());
    assert!(policy
        .quint_identity(Engine::Tlc)
        .unwrap()
        .contains("tlx abc"));
    assert_eq!(policy.identity(Engine::Tlx).as_deref(), Some("tlx abc"));
    assert_eq!(policy.identity(Engine::Tlc).as_deref(), Some("tlc J"));
    policy.tlx_rev = Some("\n".into());
    assert_eq!(policy.identity(Engine::Tlx), None);
}

#[test]
fn expected_results_follow_tlcq_configuration_headers() {
    use crate::{tla_expectation, Expectation};
    for text in [
        "",
        "\\* passes\nINIT Init \\* must fail X",
        " \\* must fail X",
        "\\* must failX",
    ] {
        assert_eq!(tla_expectation(text), Expectation::Pass);
    }
    for (text, name) in [
        (
            "\\* bug: must fail SafetyC.\n\\* must fail Other",
            "SafetyC",
        ),
        ("\\* MUST FAIL Deadlock here", "deadlock"),
        ("\\* must fail\n\\* must fail Y", "Y"),
    ] {
        assert_eq!(tla_expectation(text), Expectation::Fail(name.into()));
    }
}

#[test]
fn duplicate_tla_configuration_names_are_rejected_before_submission() {
    for cfgs in [
        "[{name='Spec.cfg',engine='tlx'},{name='Spec.cfg',engine='tlc'}]",
        "['Spec.cfg',{name='Spec.cfg',engine='tlc'}]",
        "['Spec.cfg','Spec.cfg']",
    ] {
        let text = format!("[jobs.model]\nkind='tla'\nspec='Spec'\ncfgs={cfgs}");
        let error = JobFile::parse(&text).unwrap_err().to_string();
        assert!(error.contains("duplicate configuration"), "{error}");
        assert!(error.contains("Spec.cfg"), "{error}");
    }
}

const QUINT_BASE: &str = "[jobs.q]\nkind='quint'\nmodel='holder.qnt'\nmodule='holder'\ninit='init'\nstep='step'\ninvariants=['Safe']";

#[test]
fn a_job_file_can_set_tlc_opts_for_a_quint_job() {
    let opts = |extra: &str| {
        JobFile::parse(&format!("{QUINT_BASE}{extra}"))
            .map(|file| file.quint("q").unwrap().unwrap().tlc_opts.clone())
    };
    assert_eq!(opts("").unwrap(), [] as [String; 0]);
    assert_eq!(
        opts("\ntlc_opts=['-deadlock','-deadlock']").unwrap(),
        ["-deadlock"]
    );
    // Only the TLA kind's one option is allowed, and it must be a list of strings.
    opts("\ntlc_opts=['-simulate']").unwrap_err();
    opts("\ntlc_opts='-deadlock'").unwrap_err();
}

#[test]
fn tlc_opts_is_part_of_the_content_id() {
    let options = |extra: &str| {
        let file = JobFile::parse(&format!("{QUINT_BASE}{extra}")).unwrap();
        file.quint("q")
            .unwrap()
            .unwrap()
            .identity_options("holder.qnt")
    };
    let contents = crate::tla_contents::Contents::new(
        vec![crate::tla_contents::File {
            path: "model/holder.qnt".into(),
            bytes: b"module holder {}".to_vec(),
        }],
        crate::tla_contents::Limits::default(),
    )
    .unwrap();
    let id = |options: &[String]| {
        crate::tla_id::id(&crate::tla_id::manifest(
            "holder", &contents, options, "tlx abc",
        ))
    };
    let (absent, empty, one, twice) = (
        options(""),
        options("\ntlc_opts=[]"),
        options("\ntlc_opts=['-deadlock']"),
        options("\ntlc_opts=['-deadlock','-deadlock']"),
    );
    assert_ne!(id(&absent), id(&one));
    // An empty list is what an absent field means, so existing jobs keep their cached verdicts.
    assert_eq!(id(&absent), id(&empty));
    assert_eq!(id(&one), id(&twice));
}
