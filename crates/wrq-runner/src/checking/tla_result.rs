//! TLC-format counters and expected-result settlement, carried over from tlcq's tlc.rs.
use crate::Outcome;
use serde::{Deserialize, Serialize};
use wrq_core::Expectation;

/// State counters from the final summary, or the latest progress line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    /// Search depth.
    pub depth: u64,
    /// States generated, including duplicates.
    pub generated: u64,
    /// Distinct states found.
    pub distinct: u64,
    /// States pending expansion.
    pub queue: u64,
}

/// The TLA payload of the supervisor's generic facts envelope.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TlaFacts {
    /// Queue probe evaluated only for the report, never for automatic resizing.
    #[serde(default)]
    pub probe: Option<Probe>,
    /// Latest engine counters.
    pub counts: Option<Counts>,
    /// Engine diagnostics beginning with `Error:`.
    pub errors: Vec<String>,
    /// Engine reported exhausting memory; distinct from a container memory kill.
    pub out_of_memory: bool,
    /// Complete checkpoint retained beneath the copied state directory.
    pub checkpoint: Option<std::path::PathBuf>,
}

/// Queue pressure at the final counters, with growth since this attempt's first sample.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Probe {
    /// Pending states as a percentage of distinct states.
    pub queue_percent: u64,
    /// Queue increase as a percentage of final distinct states; unknown with one sample.
    pub growth_percent: Option<u64>,
    /// Queue is at least 40% of distinct states or grew by at least 10% of them.
    pub expanding: bool,
}

pub(crate) fn summarize(log: &str) -> TlaFacts {
    let mut facts = TlaFacts::default();
    let mut first = None;
    let mut samples = 0;
    for line in log.lines() {
        let progress = line
            .strip_prefix("Progress(")
            .and_then(|s| s.split_once(')'));
        let counters = progress
            .and_then(|(_, s)| s.split_once(": ").map(|(_, s)| s))
            .unwrap_or(line);
        if let Some(mut counts) = progress_counts(line).or_else(|| counts(counters)) {
            first.get_or_insert(counts.queue);
            samples += 1;
            counts.depth = progress
                .and_then(|(d, _)| number(d))
                .unwrap_or_else(|| facts.counts.map_or(0, |c| c.depth));
            facts.counts = Some(counts);
        }
        if let Some(depth) = line
            .strip_prefix("The depth of the complete state graph search is ")
            .and_then(|s| number(s.trim_end_matches('.')))
        {
            if let Some(counts) = &mut facts.counts {
                counts.depth = depth;
            }
        }
        if let Some(generated) = line
            .strip_prefix("The number of states generated:")
            .and_then(|s| number(s.trim().trim_end_matches('.')))
        {
            facts.counts.get_or_insert_default().generated = generated;
        }
        if let Some(depth) = line
            .strip_prefix("The maximum length of the traces is ")
            .and_then(|s| number(s.trim().trim_end_matches('.')))
        {
            facts.counts.get_or_insert_default().depth = depth;
        }
        if line.starts_with("Error: ") {
            facts.errors.push(line.into());
        }
        facts.out_of_memory |= line.contains("OutOfMemoryError") || line.contains("out of memory");
    }
    if let Some(counts) = facts.counts.filter(|counts| counts.distinct > 0) {
        let percent = |n: u64| {
            u64::try_from(u128::from(n) * 100 / u128::from(counts.distinct)).unwrap_or(u64::MAX)
        };
        let growth = counts.queue.saturating_sub(first.unwrap_or(0));
        facts.probe = Some(Probe {
            queue_percent: percent(counts.queue),
            growth_percent: (samples > 1).then(|| percent(growth)),
            expanding: u128::from(counts.queue) * 100 >= u128::from(counts.distinct) * 40
                || (samples > 1 && u128::from(growth) * 100 >= u128::from(counts.distinct) * 10),
        });
    }
    facts
}

pub(crate) fn progress_counts(line: &str) -> Option<Counts> {
    let (depth, rest) = line.strip_prefix("Progress(")?.split_once(')')?;
    let (_, counters) = rest.split_once(": ")?;
    let mut result = counts(counters)?;
    result.depth = number(depth)?;
    Some(result)
}

fn counts(line: &str) -> Option<Counts> {
    let mut parts = line.split(", ");
    let mut take = |phrase: &str| {
        let (n, words) = parts.next()?.split_once(' ')?;
        words.starts_with(phrase).then_some(())?;
        number(n)
    };
    Some(Counts {
        depth: 0,
        generated: take("states generated")?,
        distinct: take("distinct states found")?,
        queue: take("states left on queue")?,
    })
}

fn number(s: &str) -> Option<u64> {
    s.replace(',', "").parse().ok()
}

/// Exit code (`EX_DATAERR`) returned for TLA+ configuration or specification parse/semantic errors.
pub const TLA_PARSE_ERROR_EXIT: i32 = 65;

pub(crate) fn is_parse_or_semantic_error_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    lower.contains("parse error")
        || lower.contains("syntax error")
        || lower.contains("semantic error")
        || lower.contains("failed to parse")
        || lower.contains("parsing or semantic analysis failed")
}

pub(crate) fn is_parse_or_semantic_error(errors: &[String]) -> bool {
    errors
        .iter()
        .any(|line| is_parse_or_semantic_error_line(line))
}

/// Judge only completed checker verdicts against the configuration's expected result.
/// Repeating settlement over the same facts produces the same outcome.
pub fn settle_tla(exit: Option<i32>, expected: &Expectation, facts: &TlaFacts) -> Outcome {
    let code = match exit {
        Some(code @ (0 | 10..=14)) => code,
        Some(75..=77 | 150..=151) => return Outcome::Failed(TLA_PARSE_ERROR_EXIT),
        Some(_) if !facts.out_of_memory && is_parse_or_semantic_error(&facts.errors) => {
            return Outcome::Failed(TLA_PARSE_ERROR_EXIT);
        }
        other => {
            return Outcome::Error(if facts.out_of_memory {
                "engine ran out of memory".into()
            } else {
                let status = other.map_or_else(
                    || "terminated without an exit status".into(),
                    |code| format!("exit {code}"),
                );
                format!(
                    "checker did not complete: {status}{}",
                    facts
                        .errors
                        .first()
                        .map_or_else(String::new, |error| format!("; {error}"))
                )
            })
        }
    };
    let met = match expected {
        Expectation::Pass => code == 0,
        Expectation::Fail(property) if property == "deadlock" => {
            code != 0
                && facts
                    .errors
                    .iter()
                    .any(|e| e.starts_with("Error: Deadlock reached"))
        }
        Expectation::Fail(property) => {
            code != 0
                && facts
                    .errors
                    .iter()
                    .any(|e| violated_property(e) == Some(property.as_str()))
        }
    };
    if met {
        Outcome::Passed
    } else {
        Outcome::Unexpected
    }
}

pub(crate) fn is_violation_detail(detail: &str) -> bool {
    let violation = detail.starts_with("is violated") || detail.starts_with("was violated");
    let unwitnessed = detail.starts_with("never witnessed")
        || detail.starts_with("was never witnessed")
        || (detail.starts_with("at line ") && detail.ends_with("was never witnessed."));
    violation || unwitnessed
}

fn violated_property(line: &str) -> Option<&str> {
    let rest = [
        "Error: Invariant ",
        "Error: Action property ",
        "Error: Temporal property ",
        "Error: Property ",
        "Error: The _POSSIBLE predicate ",
    ]
    .into_iter()
    .find_map(|prefix| line.strip_prefix(prefix))?;
    let (name, detail) = rest.split_once(' ')?;
    is_violation_detail(detail).then_some(name)
}
