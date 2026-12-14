//! Why a job is paused: a kind that decides what the job waits for, and the text shown to people.

use crate::lifecycle::{HOST_RESTART, RUNNER_STOP};
use serde::{Deserialize, Serialize};

/// What a paused job waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PauseKind {
    /// The owner paused it (`wrq tla pause` or the page). It waits for the owner.
    Requested,
    /// It reached the running-time cap of its size: a size violation that needs a decision.
    Cap,
    /// A runner stop or host restart took its containers: the system paused it, nobody decided.
    Interrupted,
    /// A resume stopped before it made a checkpoint of its own.
    ResumeFailed,
}

impl PauseKind {
    /// The name the job API shows: `requested`, `cap`, `interrupted` or `resume_failed`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Requested => "requested",
            Self::Cap => "cap",
            Self::Interrupted => "interrupted",
            Self::ResumeFailed => "resume_failed",
        }
    }
}

/// How the text of a stop at the disk cap begins; the supervisor writes it, and [`Pause::is_disk_cap`]
/// reads it, so a pause needs no kind of its own for it: it is a [`Cap`](PauseKind::Cap) stop.
pub(crate) const DISK_CAP_STOP: &str = "at its disk cap of ";

/// A pause: its kind, and the text that names the cap or checkpoint for display.
///
/// A record from before kinds existed holds only the text (`{"Paused":"..."}`) and reads as the
/// kind that text always meant, as [`From<&str>`](Pause#impl-From%3C%26str%3E-for-Pause) maps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Stored")]
pub struct Pause {
    /// What the job waits for.
    pub kind: PauseKind,
    /// The reason in words, such as `at its 1800s cap; checkpoint snapshot-2`.
    pub text: String,
}

impl Pause {
    /// A pause of a known kind.
    pub fn new(kind: PauseKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
        }
    }

    /// Whether the supervisor stopped the engine at the disk cap of its size, not the time cap.
    #[must_use]
    pub fn is_disk_cap(&self) -> bool {
        self.text.starts_with(DISK_CAP_STOP)
    }
}

/// The documented mapping of an old record's text to its kind: `paused on request…` is
/// [`Requested`](PauseKind::Requested), `after resume failed…` is
/// [`ResumeFailed`](PauseKind::ResumeFailed), the runner-stop and host-restart reasons are
/// [`Interrupted`](PauseKind::Interrupted), and any other text is a [`Cap`](PauseKind::Cap) stop.
impl From<&str> for Pause {
    fn from(text: &str) -> Self {
        let kind = if text.starts_with("paused on request") {
            PauseKind::Requested
        } else if text.starts_with("after resume failed") {
            PauseKind::ResumeFailed
        } else if text == HOST_RESTART || text == RUNNER_STOP {
            PauseKind::Interrupted
        } else {
            PauseKind::Cap
        };
        Self::new(kind, text)
    }
}

impl std::fmt::Display for Pause {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}

impl From<String> for Pause {
    fn from(text: String) -> Self {
        Self::from(text.as_str())
    }
}

/// The two shapes a stored pause has: the text alone (old records), or kind and text.
#[derive(Deserialize)]
#[serde(untagged)]
enum Stored {
    Text(String),
    Full { kind: PauseKind, text: String },
}

impl From<Stored> for Pause {
    fn from(stored: Stored) -> Self {
        match stored {
            Stored::Text(text) => text.into(),
            Stored::Full { kind, text } => Self::new(kind, text),
        }
    }
}
