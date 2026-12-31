//! Derives the wire and numeric storage representations from a single attempt field list.
//! Nested record codecs keep storage independent of the wire's UTC and duration strings.

use super::{AttemptEnd, EndReason, FreezeIntent, FreezeTime, LogLine, Signal, Step};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use wrq_core::UnixMillis;

// `@` marks wire-only attributes; `~` marks record-only ones.
macro_rules! attempt_formats {
    ($($(#[$attr:meta])* $(@[$wire:meta])? $(~{$record:meta})?
        $vis:vis $field:ident: $ty:ty,)*) => {
        /// An atomically saved attempt, including bounded logs and Docker replay positions.
        /// Its outcome precedes cleanup so restart repeats interrupted cleanup.
        #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
        pub struct Attempt {
            $($(#[$attr])* $(#[$wire])? $vis $field: $ty,)*
        }

        #[derive(Serialize, Deserialize)]
        #[serde(remote = "Attempt")]
        pub(crate) struct AttemptRecord {
            $($(#[$attr])* $(#[$record])? $field: $ty,)*
        }
    };
}
pub(super) use attempt_formats;

/// Numeric storage encoding of an attempt's end, independent of the wire format.
#[derive(Serialize, Deserialize)]
#[serde(remote = "AttemptEnd")]
pub struct StoredAttemptEnd {
    attempt: u32,
    exit_code: Option<i64>,
    signal: Signal,
    oom_killed: bool,
    error: Option<String>,
    reason: EndReason,
    ran_s: u64,
    #[serde(default)]
    started_at: Option<UnixMillis>,
    #[serde(default)]
    ended_at: Option<UnixMillis>,
    #[serde(default)]
    waited_s: Option<u64>,
}

/// Numeric storage encoding of an attempt's overload freeze clock.
#[derive(Serialize, Deserialize)]
#[serde(remote = "FreezeTime")]
pub struct StoredFreezeTime {
    since_ms: Option<u64>,
    total_ms: u64,
    #[serde(default)]
    last_unfreeze_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    control_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    observed_elapsed_ms: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "FreezeIntent")]
pub(super) struct Intent {
    frozen: bool,
    at_ms: UnixMillis,
}

/// Numeric storage encoding of a step's timestamp and marker.
#[derive(Serialize, Deserialize)]
#[serde(remote = "Step")]
pub struct StoredStep {
    timestamp_ms: u64,
    depth: u32,
    name: String,
    status: String,
}

// Expired facts carry an empty log. Only the live store owns output and replay positions.
pub(super) fn empty_log<S: Serializer>(_: &[LogLine], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_seq(std::iter::empty::<()>())
}

macro_rules! optional {
    ($name:ident, $ty:ident, $codec:literal) => {
        pub(super) mod $name {
            use super::{$ty, Deserialize, Deserializer, Serialize, Serializer};

            #[derive(Serialize)]
            struct Borrowed<'a>(#[serde(with = $codec)] &'a $ty);
            #[derive(Deserialize)]
            struct Owned(#[serde(with = $codec)] $ty);

            #[expect(clippy::ref_option, reason = "Serde passes the field by reference")]
            pub(crate) fn serialize<S: Serializer>(
                value: &Option<$ty>,
                serializer: S,
            ) -> Result<S::Ok, S::Error> {
                value.as_ref().map(Borrowed).serialize(serializer)
            }

            pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
                deserializer: D,
            ) -> Result<Option<$ty>, D::Error> {
                Ok(Option::<Owned>::deserialize(deserializer)?.map(|value| value.0))
            }
        }
    };
}

optional!(end, AttemptEnd, "super::StoredAttemptEnd");
optional!(intent, FreezeIntent, "super::Intent");

pub(super) mod steps {
    use super::{Deserialize, Deserializer, Serialize, Serializer, Step, StoredStep};

    #[derive(Serialize)]
    struct Borrowed<'a>(#[serde(with = "StoredStep")] &'a Step);
    #[derive(Deserialize)]
    struct Owned(#[serde(with = "StoredStep")] Step);

    pub(crate) fn serialize<S: Serializer>(
        value: &[Step],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(value.iter().map(Borrowed))
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<Step>, D::Error> {
        Ok(Vec::<Owned>::deserialize(deserializer)?
            .into_iter()
            .map(|value| value.0)
            .collect())
    }
}
