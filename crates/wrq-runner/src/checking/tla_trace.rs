//! Pure parser for TLA+ / TLC / tlx counterexample traces, structured violations, and wait
//! summaries (`wrq wait --summary --json` and `wrq tla trace`).

use crate::tla_result::{
    is_parse_or_semantic_error_line, is_violation_detail, summarize, Counts, TlaFacts,
};
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;

/// Structured property or deadlock violation extracted from checker `Error:` diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TlaViolation {
    /// Violation class (`invariant`, `action_property`, `temporal_property`, `property`, `possible`, `deadlock`).
    pub kind: String,
    /// Violated property or invariant name, absent for `deadlock`.
    pub name: Option<String>,
}

/// One state in a parsed TLA+ counterexample trace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceState {
    /// 1-based state index printed by TLC/tlx.
    pub index: usize,
    /// Action or predicate label (e.g. `Initial predicate` or `Next`).
    pub label: String,
    /// Variable assignments printed for this state.
    pub body: String,
}

/// Lasso / cycle terminator for a temporal counterexample trace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraceLasso {
    /// 1-based target state index when `kind == "back_to_state"`, absent for `stuttering`.
    pub back_to: Option<usize>,
    /// Terminator kind (`back_to_state` or `stuttering`).
    pub kind: String,
    /// Action or terminator label printed by the checker.
    pub label: String,
}

/// Parsed TLA+ counterexample trace.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TlaTrace {
    /// Ordered trace states.
    pub states: Vec<TraceState>,
    /// Ordered action labels (one per state after the initial state).
    pub actions: Vec<String>,
    /// Optional lasso or stuttering terminator for liveness counterexamples.
    pub lasso: Option<TraceLasso>,
}

/// State-space counters included in `wrq wait --summary --json`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TlaSummaryCounts {
    /// Total states generated, including duplicates.
    pub generated: u64,
    /// Distinct states found.
    pub distinct: u64,
    /// States left on the queue.
    pub queue: u64,
    /// Maximum search depth reached.
    pub depth: u64,
    /// Whether the checker reported symmetry or optimization state-space reduction.
    pub optimization_reduced: bool,
}

impl TlaSummaryCounts {
    /// Build summary counts from `Counts` and an `optimization_reduced` flag.
    #[must_use]
    pub const fn from_counts(counts: Counts, optimization_reduced: bool) -> Self {
        Self {
            generated: counts.generated,
            distinct: counts.distinct,
            queue: counts.queue,
            depth: counts.depth,
            optimization_reduced,
        }
    }
}

/// Structured summary emitted by `wrq wait --summary --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TlaSummary {
    /// Job id.
    pub id: String,
    /// Checker engine (`tlx` or `tlc`), when known.
    pub engine: Option<String>,
    /// Outcome kind (`passed`, `unexpected`, `failed`, `oom`, `timeout`, `cancelled`, `paused`, `error`).
    pub outcome: String,
    /// Process exit code returned by `wrq wait`.
    pub exit_code: i32,
    /// Structured violation class when a property or deadlock failed.
    pub violation_type: Option<String>,
    /// Violated property or invariant name, when applicable.
    pub violation_name: Option<String>,
    /// First parse or semantic error diagnostic, when present.
    pub parse_error: Option<String>,
    /// Final or latest state-space counters.
    pub counts: Option<TlaSummaryCounts>,
    /// Cumulative running time in milliseconds.
    pub running_ms: u64,
    /// Number of states in the counterexample trace (0 if none).
    pub trace_length: usize,
    /// Ordered action names in the counterexample trace.
    pub actions: Vec<String>,
    /// Optional lasso or stuttering terminator for liveness counterexamples.
    pub lasso: Option<TraceLasso>,
}

/// Extract a structured violation from checker `Error:` lines.
#[must_use]
pub fn parse_tla_violation(errors: &[String]) -> Option<TlaViolation> {
    for line in errors {
        if line.starts_with("Error: Deadlock reached") {
            return Some(TlaViolation {
                kind: "deadlock".into(),
                name: None,
            });
        }
        for (prefix, kind) in [
            ("Error: Invariant ", "invariant"),
            ("Error: Action property ", "action_property"),
            ("Error: Temporal property ", "temporal_property"),
            ("Error: Property ", "property"),
            ("Error: The _POSSIBLE predicate ", "possible"),
        ] {
            if let Some(rest) = line.strip_prefix(prefix) {
                if let Some((name, detail)) = rest.split_once(' ') {
                    if is_violation_detail(detail) {
                        return Some(TlaViolation {
                            kind: kind.into(),
                            name: Some(name.trim_end_matches('.').to_owned()),
                        });
                    }
                }
            }
        }
    }
    None
}

/// Return the first parse or semantic error diagnostic from `errors`, if any.
#[must_use]
pub fn parse_tla_parse_error(errors: &[String]) -> Option<String> {
    errors
        .iter()
        .find(|line| is_parse_or_semantic_error_line(line))
        .cloned()
}

/// Detect whether the checker log indicates symmetry or optimization state-space reduction.
#[must_use]
pub fn detect_optimization_reduced(log: &str) -> bool {
    log.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.contains("symmetry")
            && (lower.contains("reduc") || lower.contains("detected") || lower.contains("enabled"))
            || lower.contains("optimization-reduced")
            || lower.contains("optimization reduced")
    })
}

/// Parse a TLC or `tlx` counterexample trace from a checker log.
#[must_use]
pub fn parse_tla_trace(log: &str) -> TlaTrace {
    let mut states: Vec<TraceState> = Vec::new();
    let mut lasso: Option<TraceLasso> = None;
    let mut current: Option<(usize, String, Vec<String>)> = None;

    for raw_line in log.lines() {
        let trimmed = raw_line.trim();
        if let Some(found_lasso) = parse_lasso_line(trimmed) {
            flush_state(&mut current, &mut states);
            lasso = Some(found_lasso);
            continue;
        }
        if let Some((index, label)) = parse_state_header(trimmed) {
            flush_state(&mut current, &mut states);
            current = Some((index, label, Vec::new()));
            continue;
        }
        if let Some((_, _, body)) = &mut current {
            if is_trace_terminator(trimmed) {
                flush_state(&mut current, &mut states);
            } else if !trimmed.is_empty() {
                body.push(raw_line.trim_end().to_owned());
            }
        }
    }
    flush_state(&mut current, &mut states);

    let actions = states
        .iter()
        .skip(1)
        .map(|s| s.label.clone())
        .collect::<Vec<_>>();
    TlaTrace {
        states,
        actions,
        lasso,
    }
}

/// Summarize raw checker log text into `TlaFacts` (counters, errors, OOM flag).
#[must_use]
pub fn summarize_tla_log(log: &str) -> TlaFacts {
    summarize(log)
}

/// Render a parsed counterexample trace as readable plain text.
#[must_use]
pub fn format_tla_trace_text(trace: &TlaTrace) -> String {
    if trace.states.is_empty() {
        return "no counterexample trace found\n".into();
    }
    let mut out = String::new();
    for state in &trace.states {
        let _ = writeln!(out, "State {}: <{}>", state.index, state.label);
        if !state.body.is_empty() {
            let _ = writeln!(out, "{}", state.body);
        }
    }
    if let Some(lasso) = &trace.lasso {
        if let Some(target) = lasso.back_to {
            let _ = writeln!(out, "Back to state {target}: <{}>", lasso.label);
        } else {
            let _ = writeln!(out, "{}", lasso.label);
        }
    }
    out
}

/// Render a [`TlaSummary`] as compact human-readable plain text.
#[must_use]
pub fn format_tla_summary_text(summary: &TlaSummary) -> String {
    let mut out = String::new();
    let engine = summary.engine.as_deref().unwrap_or("unknown");
    let _ = writeln!(
        out,
        "job {} engine={engine} outcome={} exit={} running_ms={}",
        summary.id, summary.outcome, summary.exit_code, summary.running_ms
    );
    if let Some(vtype) = &summary.violation_type {
        let name = summary.violation_name.as_deref().unwrap_or("-");
        let _ = writeln!(out, "violation: {vtype} {name}");
    }
    if let Some(err) = &summary.parse_error {
        let _ = writeln!(out, "parse_error: {err}");
    }
    if let Some(c) = summary.counts {
        let _ = writeln!(
            out,
            "counts: generated={} distinct={} queue={} depth={} optimization_reduced={}",
            c.generated, c.distinct, c.queue, c.depth, c.optimization_reduced
        );
    }
    if summary.trace_length > 0 {
        let _ = writeln!(
            out,
            "trace: length={} actions=[{}]",
            summary.trace_length,
            summary.actions.join(", ")
        );
    }
    if let Some(lasso) = &summary.lasso {
        let _ = writeln!(out, "lasso: {} ({})", lasso.kind, lasso.label);
    }
    out
}

fn flush_state(current: &mut Option<(usize, String, Vec<String>)>, states: &mut Vec<TraceState>) {
    if let Some((index, label, body)) = current.take() {
        states.push(TraceState {
            index,
            label,
            body: body.join("\n"),
        });
    }
}

fn clean_angle_label(raw: &str) -> String {
    let trimmed = raw.trim();
    let inner = trimmed
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(trimmed);
    inner
        .split_once(" line ")
        .map_or(inner, |(name, _)| name)
        .trim()
        .to_owned()
}

fn parse_state_header(line: &str) -> Option<(usize, String)> {
    let rest = line.strip_prefix("State ")?;
    let (num, label) = rest.split_once(':')?;
    let index = num.trim().parse::<usize>().ok()?;
    Some((index, clean_angle_label(label)))
}

fn parse_lasso_line(line: &str) -> Option<TraceLasso> {
    // Handles `Back to state N: <Action>`, `State K: Back to state N: <Action>`,
    // `K: Back to state N: <Action>`, and `Back to state N.`.
    let rest = line
        .split_once(": Back to state ")
        .map(|(_, tail)| tail)
        .or_else(|| line.strip_prefix("Back to state "));
    if let Some(tail) = rest {
        let (num, label) = tail.split_once(':').unwrap_or((tail, ""));
        if let Ok(target) = num.trim().trim_end_matches('.').parse::<usize>() {
            return Some(TraceLasso {
                back_to: Some(target),
                kind: "back_to_state".into(),
                label: clean_angle_label(label),
            });
        }
    }
    if line == "Stuttering" || line.ends_with(": Stuttering") {
        return Some(TraceLasso {
            back_to: None,
            kind: "stuttering".into(),
            label: "Stuttering".into(),
        });
    }
    None
}

fn is_trace_terminator(trimmed: &str) -> bool {
    trimmed.starts_with("Progress(")
        || trimmed.starts_with("Finished in ")
        || trimmed.starts_with("Error: ")
        || trimmed.starts_with("The depth of the complete state graph")
        || trimmed.starts_with("The number of states generated:")
        || (trimmed.contains("states generated, ") && trimmed.contains("distinct states found"))
        || trimmed.ends_with("states left on queue.")
}
