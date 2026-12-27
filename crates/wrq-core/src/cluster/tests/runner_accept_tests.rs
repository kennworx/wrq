use crate::{AcceptAction, AcceptEvent, RunnerAcceptState};

// r[verify cluster.runner-accept]
#[test]
fn burst_arrivals_dispatch_immediately_up_to_limit_then_defer() {
    let mut state = RunnerAcceptState::new(3);
    assert!(state.can_accept());
    assert!(state.listener_open());
    assert!(!state.stopping());
    assert!(!state.is_drained());

    assert_eq!(
        state.step(AcceptEvent::ConnectionArrived),
        AcceptAction::Dispatch
    );
    assert_eq!(
        state.step(AcceptEvent::ConnectionArrived),
        AcceptAction::Dispatch
    );
    assert_eq!(
        state.step(AcceptEvent::ConnectionArrived),
        AcceptAction::Dispatch
    );
    assert_eq!(state.in_flight(), 3);
    assert!(!state.can_accept());
    assert_eq!(
        state.step(AcceptEvent::ConnectionArrived),
        AcceptAction::Defer
    );
    assert_eq!(state.in_flight(), 3);

    assert_eq!(
        state.step(AcceptEvent::RequestFinished),
        AcceptAction::Continue
    );
    assert_eq!(state.in_flight(), 2);
    assert!(state.can_accept());
    assert_eq!(
        state.step(AcceptEvent::ConnectionArrived),
        AcceptAction::Dispatch
    );
    assert_eq!(state.in_flight(), 3);
}

#[test]
fn stop_while_idle_drains_immediately_and_rejects_further_arrivals() {
    let mut state = RunnerAcceptState::new(4);
    assert_eq!(
        state.step(AcceptEvent::StopRequested),
        AcceptAction::Drained
    );
    assert!(state.stopping());
    assert!(!state.listener_open());
    assert!(!state.can_accept());
    assert!(state.is_drained());
    assert_eq!(
        state.step(AcceptEvent::ConnectionArrived),
        AcceptAction::Defer
    );
}

// r[verify cluster.runner-accept]
#[test]
fn stop_with_in_flight_closes_listener_and_drains_on_last_finish() {
    let mut state = RunnerAcceptState::new(4);
    assert_eq!(
        state.step(AcceptEvent::ConnectionArrived),
        AcceptAction::Dispatch
    );
    assert_eq!(
        state.step(AcceptEvent::ConnectionArrived),
        AcceptAction::Dispatch
    );
    assert_eq!(
        state.step(AcceptEvent::StopRequested),
        AcceptAction::CloseListener
    );
    assert!(state.stopping());
    assert!(!state.listener_open());
    assert!(!state.can_accept());
    assert!(!state.is_drained());

    // Repeated stop while still draining is a no-op Continue.
    assert_eq!(
        state.step(AcceptEvent::StopRequested),
        AcceptAction::Continue
    );
    assert_eq!(
        state.step(AcceptEvent::ConnectionArrived),
        AcceptAction::Defer
    );

    assert_eq!(
        state.step(AcceptEvent::RequestFinished),
        AcceptAction::Continue
    );
    assert!(!state.is_drained());
    assert_eq!(
        state.step(AcceptEvent::RequestFinished),
        AcceptAction::Drained
    );
    assert!(state.is_drained());
    assert_eq!(state.in_flight(), 0);
}
