//! Ledger host-config snapshot compatibility.
//! Keeps newer policy fields readable without changing older nested schemas.

use super::{ForgeConfig, HostConfig};
use serde::{Deserialize, Serialize};

// Schema 4's HostConfig ignores unknown top-level fields, but its nested
// AdmitByLoad is strict. Move only the new keys and preserve every other
// JSON value, including integers outside TOML's signed 64-bit range.
pub(crate) fn write_ledger_config<S: serde::Serializer>(
    config: &HostConfig,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut fields = serde_json::to_value(config).map_err(serde::ser::Error::custom)?;
    // Older ledger readers require a marker in the saved config as well.
    if let Some(pool) = fields["tests_pool"].as_object_mut() {
        pool.insert("mode".into(), "limit".into());
    }
    // The previous named-forge reader ignores extra config fields but expects every
    // value in `forges` to be Forgejo settings.
    let object = fields.as_object_mut().expect("HostConfig is an object");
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
    if let Some(serde_json::Value::Object(load)) = fields.get_mut("admit_by_load") {
        let ramp = load.remove("ramp_max_secs");
        let extra = [
            "admit_below_load_pct",
            "target_load_pct",
            "contention_max_share",
        ]
        .into_iter()
        .filter_map(|key| load.remove(key).map(|value| (key.to_owned(), value)))
        .collect();
        fields["saved_load_policy"] = serde_json::Value::Object(extra);
        // The immediate predecessor merges saved_load_policy into its strict type.
        if let Some(ramp) = ramp {
            fields["saved_ramp_max_secs"] = ramp;
        }
    }
    // The fallback's nested policy is strict; it ignores new top-level keys.
    fields["saved_reserve_after_secs"] = config.admit_by_load.reserve_after_secs.into();
    fields["saved_warmup_secs"] = config.admit_by_load.warmup_secs.into();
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
    if let (Some(ramp), Some(serde_json::Value::Object(load))) = (
        fields.remove("saved_ramp_max_secs"),
        fields.get_mut("admit_by_load"),
    ) {
        load.insert("ramp_max_secs".into(), ramp);
    }
    if let (Some(reserve), Some(serde_json::Value::Object(load))) = (
        fields.remove("saved_reserve_after_secs"),
        fields.get_mut("admit_by_load"),
    ) {
        load.insert("reserve_after_secs".into(), reserve);
    }
    if let (Some(warmup), Some(serde_json::Value::Object(load))) = (
        fields.remove("saved_warmup_secs"),
        fields.get_mut("admit_by_load"),
    ) {
        load.insert("warmup_secs".into(), warmup);
    }
    // An omitted saved value encoded zero before the operator default changed.
    let confirm = fields
        .remove("saved_start_confirm_secs")
        .unwrap_or(0.into());
    if let serde_json::Value::Object(load) = fields
        .entry("admit_by_load")
        .or_insert_with(|| serde_json::json!({}))
    {
        load.insert("start_confirm_secs".into(), confirm);
    }
    fields.insert(
        "tests_pool".into(),
        serde_json::json!({"cpus": fields.get("general_cpus").cloned().unwrap_or_default()}),
    );
    serde_json::from_value(serde_json::Value::Object(fields)).map_err(serde::de::Error::custom)
}
