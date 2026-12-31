//! Ledger host-config snapshot compatibility.
//! Keeps newer policy fields readable without changing older nested schemas.

use super::{ForgeConfig, HostConfig};
use crate::duration_text;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::time::Duration;

#[derive(Clone, Copy)]
enum Unit {
    Seconds,
    SecondsU32,
    Millis,
    DaysU32,
}

impl Unit {
    fn nanos(self) -> u128 {
        match self {
            Self::Seconds | Self::SecondsU32 => 1_000_000_000,
            Self::Millis => 1_000_000,
            Self::DaysU32 => 86_400_000_000_000,
        }
    }

    fn max_count(self) -> u64 {
        match self {
            Self::Seconds | Self::Millis => u64::MAX,
            Self::SecondsU32 | Self::DaysU32 => u64::from(u32::MAX),
        }
    }

    fn count(self, duration: Duration) -> Option<u64> {
        let nanos = duration.as_nanos();
        let scale = self.nanos();
        if !nanos.is_multiple_of(scale) {
            return None;
        }
        let count = u64::try_from(nanos / scale).ok()?;
        (count <= self.max_count()).then_some(count)
    }

    fn duration(self, count: u64) -> Option<Duration> {
        if count > self.max_count() {
            return None;
        }
        Some(match self {
            Self::Seconds | Self::SecondsU32 => Duration::from_secs(count),
            Self::Millis => Duration::from_millis(count),
            Self::DaysU32 => Duration::from_secs(count * 86_400),
        })
    }
}

pub(super) fn validate_operator_durations(
    metrics: &super::MetricRetention,
    retention: &super::RetentionPolicy,
    load: &super::AdmitByLoad,
    history: &super::AdmitByHistory,
    overload: &super::OverloadThresholds,
) -> Result<(), super::ConfigError> {
    for (field, unit, duration) in [
        ("metrics.raw_retention", DaysU32, metrics.raw_retention),
        (
            "metrics.rollup_retention",
            DaysU32,
            metrics.rollup_retention,
        ),
        ("retention.attempts", Seconds, retention.attempts),
        ("retention.archives", Seconds, retention.archives),
        (
            "admit_by_load.settle",
            SecondsU32,
            Duration::from_secs(load.settle_secs),
        ),
        (
            "admit_by_load.ramp_max",
            SecondsU32,
            Duration::from_secs(load.ramp_max_secs),
        ),
        (
            "admit_by_history.cpu_profile_horizon",
            SecondsU32,
            history.cpu_profile_horizon,
        ),
        (
            "admit_by_history.cpu_live_window",
            SecondsU32,
            history.cpu_live_window,
        ),
        ("overload_freeze.window", SecondsU32, overload.window),
    ] {
        if unit.count(duration).is_none() {
            let requirement = match unit {
                DaysU32 => "whole days, up to 4294967295d",
                SecondsU32 => "whole seconds, up to 4294967295s",
                Seconds => "whole seconds",
                Millis => "whole milliseconds",
            };
            return Err(super::ConfigError::UnstorableDuration { field, requirement });
        }
    }
    Ok(())
}

type Field = (&'static str, &'static str, Unit);
use Unit::{DaysU32, Millis, Seconds, SecondsU32};

const IMAGES: &[Field] = &[
    ("image_sweep_interval", "image_sweep_interval_secs", Seconds),
    ("image_job_min_age", "image_job_min_age_secs", Seconds),
    (
        "image_prepared_min_age",
        "image_prepared_min_age_secs",
        Seconds,
    ),
    ("image_teardown_grace", "image_teardown_grace_secs", Seconds),
];
const CONTACT: &[Field] = &[
    ("silent_after", "silent_after_secs", Seconds),
    ("down_after", "down_after_secs", Seconds),
    ("lost_grace", "lost_grace_secs", Seconds),
];
const METRICS: &[Field] = &[
    ("raw_retention", "raw_days", DaysU32),
    ("rollup_retention", "rollup_days", DaysU32),
];
const RETENTION: &[Field] = &[
    ("attempts", "attempts", Seconds),
    ("archives", "archives", Seconds),
];
const LOAD: &[Field] = &[
    ("settle", "settle_secs", SecondsU32),
    ("ramp_max", "ramp_max_secs", SecondsU32),
    ("start_confirm", "start_confirm_secs", SecondsU32),
    ("reserve_after", "reserve_after_secs", SecondsU32),
    ("warmup", "warmup_secs", SecondsU32),
];
const ADMISSION: &[Field] = &[
    ("reserve_after", "after_ms", Millis),
    ("reserve_max", "max_ms", Millis),
];
const HISTORY: &[Field] = &[
    (
        "cpu_profile_horizon",
        "cpu_profile_horizon_secs",
        SecondsU32,
    ),
    ("cpu_live_window", "cpu_live_window_secs", SecondsU32),
];
const OVERLOAD: &[Field] = &[("window", "window_secs", SecondsU32)];
const SIZE: &[Field] = &[("time_cap", "time_cap_secs", Seconds)];
const FORGE: &[Field] = &[
    ("poll_interval", "poll_interval_secs", Seconds),
    ("ci_cap", "ci_cap_secs", Seconds),
    ("grace", "grace_secs", Seconds),
    ("freeze_cap", "freeze_cap_secs", SecondsU32),
];

#[derive(Clone, Copy)]
enum Direction {
    Save,
    Restore,
}

impl Direction {
    // Change only known duration keys in the existing snapshot map. JSON numbers are the
    // stored representation; the serde text values exist only at the HostConfig boundary.
    fn apply(self, object: &mut Map<String, Value>, fields: &[Field]) -> Result<(), String> {
        for &(text, stored, unit) in fields {
            let (source, target) = match self {
                Self::Save => (text, stored),
                Self::Restore => (stored, text),
            };
            if matches!(self, Self::Restore) && source != target && object.contains_key(target) {
                return Err(format!(
                    "expected saved config field `{source}`, not `{target}`"
                ));
            }
            if let Some(value) = object.remove(source) {
                let converted = match self {
                    Self::Save => value
                        .as_str()
                        .and_then(duration_text::parse)
                        .and_then(|duration| unit.count(duration))
                        .map(Value::from),
                    Self::Restore => value
                        .as_u64()
                        .and_then(|count| unit.duration(count))
                        .map(duration_text::format)
                        .map(Value::from),
                };
                object.insert(
                    target.into(),
                    converted.ok_or_else(|| {
                        format!("duration `{text}` cannot be represented as saved field `{stored}`")
                    })?,
                );
            }
        }
        Ok(())
    }

    fn config(self, object: &mut Map<String, Value>) -> Result<(), String> {
        self.apply(object, IMAGES)?;
        for (key, fields) in [
            ("contact", CONTACT),
            ("metrics", METRICS),
            ("retention", RETENTION),
            ("admit_by_load", LOAD),
            ("admission", ADMISSION),
            ("admit_by_history", HISTORY),
            ("overload_freeze", OVERLOAD),
        ] {
            if let Some(Value::Object(policy)) = object.get_mut(key) {
                self.apply(policy, fields)?;
            }
        }
        if let Some(Value::Object(sizes)) = object.get_mut("sizes") {
            for size in ["small", "medium", "big"] {
                if let Some(Value::Object(spec)) = sizes.get_mut(size) {
                    self.apply(spec, SIZE)?;
                }
            }
        }
        for key in ["forges", "forgejo"] {
            if let Some(Value::Object(forges)) = object.get_mut(key) {
                // The legacy single-Forgejo object has a required string token_file;
                // a named map may itself have a forge with that name.
                if forges.get("token_file").is_some_and(Value::is_string) {
                    self.apply(forges, FORGE)?;
                    continue;
                }
                for forge in forges.values_mut().filter_map(Value::as_object_mut) {
                    let tag = ["github", "gitlab", "gitea"]
                        .into_iter()
                        .find(|tag| forge.contains_key(*tag));
                    let settings = match tag {
                        Some(tag) => forge.get_mut(tag).and_then(Value::as_object_mut),
                        None => Some(forge),
                    };
                    if let Some(settings) = settings {
                        self.apply(settings, FORGE)?;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Serialize host templates stored outside a ledger with their existing numeric policy fields.
pub mod stored_host_config {
    use super::{Direction, HostConfig, Map, Value, FORGE};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    /// Persist launch settings with the same numeric duration fields as host snapshots.
    pub mod gitea {
        use super::{
            Deserialize, Deserializer, Direction, Map, Serialize, Serializer, Value, FORGE,
        };
        use crate::GiteaConfig;

        /// Write launch settings with whole-second duration counts.
        pub fn serialize<S: Serializer>(
            config: &GiteaConfig,
            output: S,
        ) -> Result<S::Ok, S::Error> {
            let mut fields = serde_json::to_value(config).map_err(serde::ser::Error::custom)?;
            Direction::Save
                .apply(
                    fields.as_object_mut().expect("GiteaConfig is an object"),
                    FORGE,
                )
                .map_err(serde::ser::Error::custom)?;
            fields.serialize(output)
        }

        /// Read stored launch settings without changing operator or wire serde.
        pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<GiteaConfig, D::Error> {
            let mut fields = Map::<String, Value>::deserialize(input)?;
            Direction::Restore
                .apply(&mut fields, FORGE)
                .map_err(serde::de::Error::custom)?;
            serde_json::from_value(Value::Object(fields)).map_err(serde::de::Error::custom)
        }
    }

    /// Write the numeric host config used in durable enrollment records.
    pub fn serialize<S: Serializer>(config: &HostConfig, output: S) -> Result<S::Ok, S::Error> {
        let mut fields = serde_json::to_value(config).map_err(serde::ser::Error::custom)?;
        Direction::Save
            .config(fields.as_object_mut().expect("HostConfig is an object"))
            .map_err(serde::ser::Error::custom)?;
        fields.serialize(output)
    }

    /// Read a numeric enrollment config without altering operator or wire serde.
    pub fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<HostConfig, D::Error> {
        let mut fields = Map::<String, Value>::deserialize(input)?;
        Direction::Restore
            .config(&mut fields)
            .map_err(serde::de::Error::custom)?;
        serde_json::from_value(Value::Object(fields)).map_err(serde::de::Error::custom)
    }
}

// Schema 4's HostConfig ignores unknown top-level fields, but its nested
// AdmitByLoad is strict. Move only the new keys and preserve every other
// JSON value, including integers outside TOML's signed 64-bit range.
pub(crate) fn write_ledger_config<S: serde::Serializer>(
    config: &HostConfig,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut fields = serde_json::to_value(config).map_err(serde::ser::Error::custom)?;
    // Older ledger readers require a marker in the saved config as well.
    if let Some(pool) = fields
        .get_mut("tests_pool")
        .and_then(serde_json::Value::as_object_mut)
    {
        pool.insert("mode".into(), "limit".into());
    }
    // The previous named-forge reader ignores extra config fields but expects every
    // value in `forges` to be Forgejo settings.
    let object = fields.as_object_mut().expect("HostConfig is an object");
    Direction::Save
        .config(object)
        .map_err(serde::ser::Error::custom)?;
    if let Some(serde_json::Value::Object(forges)) = object.get_mut("forges") {
        let github = config
            .forges
            .iter()
            .filter(|(_, forge)| matches!(forge, ForgeConfig::Github(_)))
            .filter_map(|(name, _)| forges.remove_entry(name))
            .collect::<serde_json::Map<_, _>>();
        let gitlab = config
            .forges
            .iter()
            .filter(|(_, forge)| matches!(forge, ForgeConfig::Gitlab(_)))
            .filter_map(|(name, _)| forges.remove_entry(name))
            .collect::<serde_json::Map<_, _>>();
        let gitea = config
            .forges
            .iter()
            .filter(|(_, forge)| matches!(forge, ForgeConfig::Gitea(_)))
            .filter_map(|(name, _)| forges.remove_entry(name))
            .collect::<serde_json::Map<_, _>>();
        if !github.is_empty() {
            object.insert(
                "saved_github_forges".into(),
                serde_json::Value::Object(github),
            );
        }
        if !gitlab.is_empty() {
            object.insert(
                "saved_gitlab_forges".into(),
                serde_json::Value::Object(gitlab),
            );
        }
        if !gitea.is_empty() {
            object.insert(
                "saved_gitea_forges".into(),
                serde_json::Value::Object(gitea),
            );
        }
    }
    if config.admit_by_load.start_confirm_secs != 0 {
        object.insert(
            "saved_start_confirm_secs".into(),
            config.admit_by_load.start_confirm_secs.into(),
        );
    }
    if let Some(serde_json::Value::Object(load)) = object.get_mut("admit_by_load") {
        let ramp = load.remove("ramp_max_secs");
        load.remove("start_confirm_secs");
        load.remove("reserve_after_secs");
        load.remove("warmup_secs");
        let extra = [
            "admit_below_load_pct",
            "target_load_pct",
            "contention_max_share",
        ]
        .into_iter()
        .filter_map(|key| load.remove(key).map(|value| (key.to_owned(), value)))
        .collect();
        object.insert("saved_load_policy".into(), serde_json::Value::Object(extra));
        if let Some(ramp) = ramp {
            object.insert("saved_ramp_max_secs".into(), ramp);
        }
    }
    object.insert(
        "saved_reserve_after_secs".into(),
        config.admit_by_load.reserve_after_secs.into(),
    );
    object.insert(
        "saved_warmup_secs".into(),
        config.admit_by_load.warmup_secs.into(),
    );
    fields.serialize(serializer)
}

pub(crate) fn read_ledger_config<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<HostConfig, D::Error> {
    let mut fields = serde_json::Map::<String, serde_json::Value>::deserialize(deserializer)?;
    if let (Some(serde_json::Value::Object(github)), Some(serde_json::Value::Object(forges))) = (
        fields.remove("saved_github_forges"),
        fields.get_mut("forges"),
    ) {
        forges.extend(github);
    }
    if let (Some(serde_json::Value::Object(gitlab)), Some(serde_json::Value::Object(forges))) = (
        fields.remove("saved_gitlab_forges"),
        fields.get_mut("forges"),
    ) {
        forges.extend(gitlab);
    }
    if let (Some(serde_json::Value::Object(gitea)), Some(serde_json::Value::Object(forges))) = (
        fields.remove("saved_gitea_forges"),
        fields.get_mut("forges"),
    ) {
        forges.extend(gitea);
    }
    if let (Some(serde_json::Value::Object(extra)), Some(serde_json::Value::Object(load))) = (
        fields.remove("saved_load_policy"),
        fields.get_mut("admit_by_load"),
    ) {
        load.extend(extra);
    }
    for (saved, field) in [
        ("saved_ramp_max_secs", "ramp_max_secs"),
        ("saved_reserve_after_secs", "reserve_after_secs"),
        ("saved_warmup_secs", "warmup_secs"),
    ] {
        if let (Some(value), Some(Value::Object(load))) =
            (fields.remove(saved), fields.get_mut("admit_by_load"))
        {
            load.insert(field.into(), value);
        }
    }
    // A missing saved confirmation interval meant zero before the operator default changed.
    let confirm = fields
        .remove("saved_start_confirm_secs")
        .unwrap_or(0.into());
    if let Value::Object(load) = fields
        .entry("admit_by_load")
        .or_insert_with(|| Value::Object(Map::new()))
    {
        load.insert("start_confirm_secs".into(), confirm);
    }
    Direction::Restore
        .config(&mut fields)
        .map_err(serde::de::Error::custom)?;
    fields.insert(
        "tests_pool".into(),
        serde_json::json!({"cpus": fields.get("general_cpus").cloned().unwrap_or_default()}),
    );
    serde_json::from_value(serde_json::Value::Object(fields)).map_err(serde::de::Error::custom)
}
