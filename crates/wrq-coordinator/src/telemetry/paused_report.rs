//! Text shared by CLI reports and the paused job's public view.
use crate::Job;
use wrq_core::Size;
use wrq_runner::{Outcome, Pause, PauseKind};

impl Job {
    pub(crate) fn paused_report(&self) -> Option<[String; 4]> {
        match &self.outcome {
            Some(Outcome::Paused(pause)) if self.pause_kind().is_some() => {
                let fresh_size = self.smaller_size().filter(|_| {
                    pause.kind == PauseKind::ResumeFailed && self.replacement_inputs().is_ok()
                });
                Some(self.render_pause(pause, fresh_size))
            }
            _ => None,
        }
    }

    /// What happened, who acts, the next command, and what happens without action.
    pub fn pause_next_steps(&self, pause: &Pause) -> [String; 4] {
        self.next_steps
            .clone()
            .unwrap_or_else(|| self.render_pause(pause, None))
    }

    fn render_pause(&self, pause: &Pause, fresh_size: Option<Size>) -> [String; 4] {
        let reason = pause.to_string();
        let (reason, _) = reason.split_once("; checkpoint ").unwrap_or((&reason, ""));
        let reason = reason.lines().collect::<Vec<_>>().join(" ");
        let cap_s = reason
            .strip_prefix("at its ")
            .and_then(|text| text.strip_suffix("s cap"))
            .and_then(|seconds| seconds.parse::<u64>().ok());
        let ran_s = running_secs(self);
        let fixed_cpus = self
            .checkpoint_workers
            .or_else(|| self.tlc_checkpoint_cpus().ok().flatten());
        let (command, needs_disk_cap) =
            next_command(self, pause, cap_s, ran_s, fixed_cpus, fresh_size);
        let mut happened = match pause.kind {
            PauseKind::Cap => cap_stopped(&reason, cap_s, ran_s),
            PauseKind::Interrupted => reason.strip_prefix("interrupted").map_or_else(
                || format!("Interrupted: {reason}"),
                |detail| format!("Interrupted{detail}"),
            ),
            PauseKind::ResumeFailed => reason.strip_prefix("after resume failed").map_or_else(
                || format!("The resume failed: {reason}"),
                |detail| format!("The resume failed{detail}"),
            ),
            PauseKind::Requested => reason.strip_prefix("paused").map_or_else(
                || format!("Paused: {reason}"),
                |detail| format!("Paused{detail}"),
            ),
        };
        happened.push_str("; the checkpoint is kept.");
        if pause.kind == PauseKind::ResumeFailed {
            if fresh_size.is_some() {
                use std::fmt::Write as _;
                write!(
                    happened,
                    " Start a fresh run at a smaller size, or cancel it: `wrq cancel {}`.",
                    self.id
                )
                .expect("writing to a string");
            } else {
                happened.push_str(" Cancel it.");
            }
        } else if let Some(cpus) = fixed_cpus {
            use std::fmt::Write as _;
            write!(
                happened,
                " It continues with {cpus} workers, the count its TLC checkpoint fixes."
            )
            .expect("writing to a string");
        } else {
            happened.push_str(" It runs one worker per CPU of its size.");
        }
        if needs_disk_cap {
            happened.push_str(" A host operator must raise the disk cap before resuming.");
        }
        if let Some(probe) = probe_note(self).filter(|_| pause.kind == PauseKind::Cap) {
            use std::fmt::Write as _;
            write!(happened, " Queue probe: {probe}.").expect("writing to a string");
        }
        let owner = self
            .source
            .owner
            .as_ref()
            .map_or_else(String::new, |owner| format!(" ({owner:?})"));
        let worktree = self
            .original_selection
            .as_ref()
            .map_or(self.source.worktree.as_str(), |selection| {
                selection.worktree.as_str()
            });
        [
            happened,
            format!("Who: the job owner{owner}, from {worktree}."),
            command,
            "If nobody acts: the job stays paused and keeps its checkpoint; logs may expire."
                .into(),
        ]
    }
}

fn running_secs(job: &Job) -> u64 {
    let recorded = job
        .attempts
        .iter()
        .map(|attempt| attempt.ran_s)
        .fold(0, u64::saturating_add);
    let elapsed = job.attempt.as_ref().and_then(|attempt| {
        attempt
            .facts
            .as_ref()
            .map(|facts| facts.elapsed_ms)
            .or_else(|| {
                attempt
                    .ended_ms
                    .map(|end| end.saturating_sub(attempt.started_ms))
            })
    });
    recorded.max(
        job.prior_running_ms
            .saturating_add(elapsed.unwrap_or_default())
            / 1000,
    )
}

fn cap_stopped(reason: &str, cap_s: Option<u64>, ran_s: u64) -> String {
    let cap = cap_s.map_or_else(
        || reason.to_owned(),
        |seconds| format!("at its {seconds} s cap"),
    );
    let elapsed = if ran_s == 0 {
        String::new()
    } else {
        format!(" after {}m{:02}s of running", ran_s / 60, ran_s % 60)
    };
    format!("Stopped {cap}{elapsed}")
}

fn next_command(
    job: &Job,
    pause: &Pause,
    cap_s: Option<u64>,
    ran_s: u64,
    fixed_cpus: Option<u32>,
    fresh_size: Option<Size>,
) -> (String, bool) {
    if pause.kind == PauseKind::ResumeFailed {
        return (
            fresh_size.map_or_else(
                || format!("wrq cancel {}", job.id),
                |size| format!("wrq submit --from {} --size {}", job.id, size.name()),
            ),
            false,
        );
    }
    let command = format!("wrq tla resume {}", job.id);
    if pause.kind != PauseKind::Cap {
        return (command, false);
    }
    // TLC uses the CPUs that wrote the checkpoint, even if the host's size settings have changed.
    let size = job.size.filter(|_| fixed_cpus.is_none());
    let next_size = match size {
        Some(Size::Small) => Some(Size::Medium),
        Some(Size::Medium) => Some(Size::Big),
        _ => None,
    };
    if let Some(next) = next_size {
        return (format!("{command} --size {}", next.name()), false);
    }
    if pause.is_disk_cap() {
        return (command, true);
    }
    let seconds = cap_s
        .map_or(2400, |cap| cap.saturating_mul(2))
        .max(ran_s.saturating_add(1));
    let timeout = if seconds.is_multiple_of(60) {
        format!("{}m", seconds / 60)
    } else {
        format!("{seconds}s")
    };
    let command = size.map_or_else(
        || format!("{command} --timeout {timeout}"),
        |size| format!("{command} --timeout {timeout} --size {}", size.name()),
    );
    (command, false)
}

fn probe_note(job: &Job) -> Option<String> {
    job.attempt
        .as_ref()
        .and_then(|attempt| attempt.facts.as_ref())
        .and_then(|facts| facts.tla.probe.as_ref())
        .map(|probe| {
            format!(
                "queue {}% of distinct states, growth {}; {}",
                probe.queue_percent,
                probe.growth_percent.map_or_else(
                    || "unknown".into(),
                    |growth| format!("{growth}% of distinct states")
                ),
                if probe.expanding {
                    "more time likely needed"
                } else {
                    "queue below probe thresholds"
                },
            )
        })
}
