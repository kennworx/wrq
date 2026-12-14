use crate::{
    ci_control::{state_from_seen, switch_ids},
    docker::Seen,
    Error,
};
use std::{cell::RefCell, collections::VecDeque};

fn fault() -> Error {
    Error::Docker("injected".into())
}

#[test]
fn unreadable_or_unconfirmed_containers_are_errors() {
    assert_eq!(
        state_from_seen("a", Seen::Absent { confirmed: true }).unwrap(),
        None
    );
    state_from_seen("a", Seen::Absent { confirmed: false }).unwrap_err();
    state_from_seen("a", Seen::Unknown(fault())).unwrap_err();
}

#[test]
fn switch_reports_unreadable_states_and_rollbacks() {
    let ids = vec!["one".to_string(), "two".to_string()];
    let states = RefCell::new(VecDeque::from([
        Ok(Some("running".into())),
        Err(fault()),
        Err(fault()),
    ]));
    let result = switch_ids(
        &ids,
        "pause",
        "running",
        "paused",
        &mut |_: &str| states.borrow_mut().pop_front().unwrap(),
        &mut |_: &str, _: &str| Ok(()),
    );
    assert!(result.unwrap_err().to_string().contains("rollback failed"));
    let states = RefCell::new(VecDeque::from([
        Ok(Some("running".into())),
        Err(fault()),
        Ok(None),
    ]));
    let result = switch_ids(
        &ids,
        "pause",
        "running",
        "paused",
        &mut |_: &str| states.borrow_mut().pop_front().unwrap(),
        &mut |_: &str, _: &str| Ok(()),
    );
    result.unwrap_err();
}

#[test]
fn switch_reports_indeterminate_container_and_failed_reversal() {
    for (verb, from, to) in [
        ("pause", "running", "paused"),
        ("unpause", "paused", "running"),
    ] {
        let ids = vec!["uncertain-id".to_owned()];
        let states = RefCell::new(VecDeque::from([
            Ok(Some(from.to_owned())),
            Err(fault()),
            Err(fault()),
        ]));
        let error = switch_ids(
            &ids,
            verb,
            from,
            to,
            &mut |_: &str| states.borrow_mut().pop_front().unwrap(),
            &mut |_: &str, _: &str| Err(fault()),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("uncertain-id"), "{error}");
        assert!(error.contains("rollback failed"), "{error}");
        assert!(error.contains("indeterminate"), "{error}");
        let states = RefCell::new(VecDeque::from([
            Ok(Some(from.to_owned())),
            Err(fault()),
            Ok(Some(to.to_owned())),
        ]));
        let commands = RefCell::new(Vec::new());
        let error = switch_ids(
            &ids,
            verb,
            from,
            to,
            &mut |_: &str| states.borrow_mut().pop_front().unwrap(),
            &mut |action: &str, _: &str| {
                commands.borrow_mut().push(action.to_owned());
                Err(fault())
            },
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("uncertain-id") && error.contains("rollback failed"),
            "{error}"
        );
        assert_eq!(commands.borrow().len(), 2);
        assert_ne!(commands.borrow()[0], commands.borrow()[1]);
        let states = RefCell::new(VecDeque::from([
            Ok(Some(from.to_owned())),
            Err(fault()),
            Ok(Some(to.to_owned())),
        ]));
        let commands = RefCell::new(Vec::new());
        let error = switch_ids(
            &ids,
            verb,
            from,
            to,
            &mut |_: &str| states.borrow_mut().pop_front().unwrap(),
            &mut |action: &str, _: &str| {
                commands.borrow_mut().push(action.to_owned());
                if action == verb {
                    Err(fault())
                } else {
                    Ok(())
                }
            },
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("uncertain-id") && error.contains("indeterminate"),
            "{error}"
        );
        assert!(!error.contains("rollback failed"), "{error}");
        assert_eq!(commands.borrow().len(), 2);
    }
}

#[test]
fn switch_reconciles_disappearance_after_a_failed_command() {
    let ids = vec!["one".to_string()];
    let states = RefCell::new(VecDeque::from([Ok(Some("running".into())), Ok(None)]));
    switch_ids(
        &ids,
        "pause",
        "running",
        "paused",
        &mut |_: &str| states.borrow_mut().pop_front().unwrap(),
        &mut |_: &str, _: &str| Err(fault()),
    )
    .unwrap();
    let states = RefCell::new(VecDeque::from([
        Ok(Some("running".into())),
        Err(fault()),
        Ok(None),
    ]));
    switch_ids(
        &ids,
        "pause",
        "running",
        "paused",
        &mut |_: &str| states.borrow_mut().pop_front().unwrap(),
        &mut |_: &str, _: &str| Err(fault()),
    )
    .unwrap_err();
}
