use crate::{Outcome, Pause, PauseKind};

#[test]
fn each_reason_text_maps_to_its_kind() {
    for (text, kind) in [
        (
            "paused on request; checkpoint recover",
            PauseKind::Requested,
        ),
        ("at its 1800s cap; checkpoint snapshot-2", PauseKind::Cap),
        (crate::HOST_RESTART, PauseKind::Interrupted),
        (crate::RUNNER_STOP, PauseKind::Interrupted),
        (
            "after resume failed: cap reached but no complete checkpoint was retained",
            PauseKind::ResumeFailed,
        ),
        // The text of an unrecognised record is a cap stop: that was the common one.
        ("at cap", PauseKind::Cap),
    ] {
        assert_eq!(Pause::from(text).kind, kind, "{text}");
        assert_eq!(Pause::from(text).text, text);
        assert_eq!(Pause::from(text).to_string(), text);
        assert_eq!(Pause::from(text.to_string()), Pause::from(text));
    }
}

#[test]
fn an_old_record_without_a_kind_reads_by_its_text() {
    let old: Outcome =
        serde_json::from_str(r#"{"Paused":"paused on request; checkpoint recover"}"#).unwrap();
    assert_eq!(
        old,
        Outcome::Paused(Pause::new(
            PauseKind::Requested,
            "paused on request; checkpoint recover"
        ))
    );
    let old: Outcome = serde_json::from_str(r#"{"Paused":"at its 300s cap"}"#).unwrap();
    assert!(matches!(old, Outcome::Paused(ref p) if p.kind == PauseKind::Cap));
}

#[test]
fn a_new_record_keeps_its_kind_and_text() {
    let outcome = Outcome::Paused(Pause::new(PauseKind::Interrupted, "restarted"));
    let json = serde_json::to_value(&outcome).unwrap();
    assert_eq!(
        json,
        serde_json::json!({"Paused": {"kind": "interrupted", "text": "restarted"}})
    );
    assert_eq!(serde_json::from_value::<Outcome>(json).unwrap(), outcome);
}

#[test]
fn the_kinds_have_names_for_the_api() {
    let names: Vec<_> = [
        PauseKind::Requested,
        PauseKind::Cap,
        PauseKind::Interrupted,
        PauseKind::ResumeFailed,
    ]
    .map(PauseKind::name)
    .into();
    assert_eq!(names, ["requested", "cap", "interrupted", "resume_failed"]);
}

#[test]
fn every_kind_exits_75() {
    for kind in [
        PauseKind::Requested,
        PauseKind::Cap,
        PauseKind::Interrupted,
        PauseKind::ResumeFailed,
    ] {
        assert_eq!(Outcome::Paused(Pause::new(kind, "x")).exit_code(), 75);
    }
}
