fn history(good: &[&str], failing: &str, count: u8) -> wrq_manager::FallbackHistory {
    let mut history = wrq_manager::FallbackHistory {
        failing: failing.into(),
        count,
        ..Default::default()
    };
    for version in good.iter().rev() {
        history
            .good
            .enroll(version, &wrq_manager::Facts::of_this_build());
    }
    history
}

fn decision(
    source: &str,
    target: &str,
    message: &str,
    boundary: &str,
) -> wrq_manager::FallbackDecision {
    wrq_manager::FallbackDecision {
        source: source.into(),
        target: target.into(),
        message: message.into(),
        ordering_boundary: boundary.into(),
    }
}
