//! Progress of a bounded scheduled sweep; no engine calls or admission state.
use super::ImageInfo;
use std::time::{Duration, Instant};
use wrq_core::ImageReport;

const REMOVAL_LIMIT: usize = 128;
const REMOVAL_WINDOW: Duration = Duration::from_secs(10);
const NO_PROGRESS_WARNING: u64 = 3;

pub(super) struct Pass<'a> {
    after: &'a mut String,
    started: Instant,
    remaining: usize,
}

impl<'a> Pass<'a> {
    pub(super) fn new(after: &'a mut String, started: Instant) -> Self {
        Self {
            after,
            started,
            remaining: REMOVAL_LIMIT,
        }
    }

    pub(super) fn at_limit(&self) -> bool {
        self.remaining == 0 || self.started.elapsed() >= REMOVAL_WINDOW
    }

    pub(super) fn attempted(&mut self, id: &str) {
        self.remaining -= 1;
        id.clone_into(self.after);
    }
}

pub(super) fn removed(report: &mut ImageReport, image: &ImageInfo) {
    report.removed += 1;
    report.count -= 1;
    report.wrq_count -= 1;
    report.total_bytes = report.total_bytes.saturating_sub(image.size);
    if let Some(dangling) = report
        .dangling
        .as_mut()
        .filter(|_| image.repo_tags.is_empty())
    {
        *dangling -= 1;
    }
}

pub(super) fn update_streak(
    report: &mut ImageReport,
    previous: Option<&ImageReport>,
) -> Option<u64> {
    report.no_progress_passes =
        (report.warn && report.removed == 0 && report.sweep_error.is_none()).then(|| {
            previous
                .and_then(|report| report.no_progress_passes)
                .unwrap_or(0)
                .saturating_add(1)
        });
    report
        .no_progress_passes
        .filter(|passes| *passes >= NO_PROGRESS_WARNING)
}
