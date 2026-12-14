//! The shared tools volume and its renderings for CI containers.

use std::collections::BTreeMap;

/// Docker volume name.
pub const NAME: &str = "wrq-tools";
/// Mount target inside a job.
pub const PATH: &str = "/opt/wrq/tools";
/// Default install size cap, in bytes.
pub const DEFAULT_MAX_BYTES: u64 = 40 * 1024 * 1024 * 1024;

/// Labels for an explicitly created tools volume, with its creation time in milliseconds.
pub fn labels(created: u64) -> BTreeMap<&'static str, String> {
    BTreeMap::from([
        ("wrq.managed", "true".into()),
        ("wrq.component", "tools".into()),
        ("wrq.persistent", "true".into()),
        ("wrq.created", created.to_string()),
    ])
}

/// Runner container options for the mount and cap.
pub fn container_option(max_bytes: u64) -> String {
    format!("-v {NAME}:{PATH} -e WRQ_TOOLS_MAX_BYTES={max_bytes}")
}

/// Compose long-form mount for the same volume.
pub fn compose_mount() -> serde_norway::Mapping {
    use serde_norway::Value;
    [("type", "volume"), ("source", NAME), ("target", PATH)]
        .into_iter()
        .map(|(key, value)| (Value::from(key), Value::from(value)))
        .collect()
}

/// Shared download directories and cap. `wrq-tools-exec` sets the project paths.
pub fn environment(max_bytes: u64) -> BTreeMap<&'static str, String> {
    let mut env: BTreeMap<_, _> = [
        ("PLAYWRIGHT_BROWSERS_PATH", "playwright"),
        ("QUINT_HOME", "quint"),
        ("PUPPETEER_CACHE_DIR", "puppeteer"),
        ("npm_config_cache", "npm"),
        ("BUN_INSTALL_CACHE_DIR", "bun"),
    ]
    .into_iter()
    .map(|(key, dir)| (key, format!("{PATH}/{dir}")))
    .collect();
    env.insert("WRQ_TOOLS_MAX_BYTES", max_bytes.to_string());
    env
}
