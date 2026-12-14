//! The vocabulary of a job as the ledger sees it: its kind, the side of the host it is home on, the
//! size of a TLA job, and the request a client submits.

use serde::{Deserialize, Serialize};
use std::fmt;

/// The id of a job; unique among the jobs a ledger holds.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct JobId(String);

impl JobId {
    /// An id from its text.
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }
}

impl fmt::Display for JobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The kinds of job; they decide the side a job is home on and its default priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobKind {
    /// A compose project that declares its own CPUs and memory.
    Container,
    /// A TLA+ check, measured by its [`Size`].
    Tla,
    /// A Quint check; the TLA kind plus a prepare step, so measured by its [`Size`] too.
    Quint,
}

impl JobKind {
    /// The side whose CPUs are this kind's home.
    pub fn side(self) -> Side {
        match self {
            Self::Container => Side::General,
            Self::Tla | Self::Quint => Side::Tla,
        }
    }

    /// The priority a job of this kind gets when it declares none: tests above TLA and Quint.
    pub fn default_priority(self) -> i32 {
        match self {
            Self::Container => 100,
            Self::Tla | Self::Quint => 50,
        }
    }
}

/// One side of a host: the TLA-affined CPUs, or the general ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    /// The TLA-affined CPUs, home to TLA and Quint jobs.
    Tla,
    /// The general CPUs, home to container jobs.
    General,
}

/// A TLA job's size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Size {
    /// Seconds to minutes: 1 slot by default.
    #[serde(alias = "small")]
    Small,
    /// Minutes to a dozen minutes: 2 slots by default.
    #[serde(alias = "medium")]
    Medium,
    /// An hour or more: 4 slots by default.
    #[serde(alias = "big")]
    Big,
}

impl Size {
    /// Every size, smallest first.
    pub const ALL: [Self; 3] = [Self::Small, Self::Medium, Self::Big];

    /// The size's name as the host config writes it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Big => "big",
        }
    }
}

/// What a client submits. Which fields a kind needs: a container job declares `cpus` and `memory_mib`,
/// a TLA or Quint job declares a `size` (its CPUs and memory then come from the host config when it
/// is admitted, so a reload applies). A missing one is rejected by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRequest {
    /// The job's id.
    pub id: JobId,
    /// The job's kind.
    pub kind: JobKind,
    /// The job's priority; the kind's default when `None`.
    pub priority: Option<i32>,
    /// A container job's CPU limit, or the CPUs a TLC checkpoint fixes for a model job's resume.
    pub cpus: Option<u32>,
    /// A container job's memory limit or an explicit TLA recovery override, in MiB.
    pub memory_mib: Option<u64>,
    /// A TLA or Quint job's size.
    pub size: Option<Size>,
}
