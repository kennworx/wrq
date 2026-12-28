//! Host decoder from the predecessor client (a03d4760). Its nested wire types are unchanged.
use serde::Deserialize;
use wrq_api::types::{
    Admission, Cpu, CpuPressure, DiskSpace, DiskWrites, HostTopologyCpu, ImageReport, PoolView,
    Waiting,
};

fn required_option<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(deserializer)
}
fn double_option<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(deserializer).map(Some)
}
#[derive(Debug, PartialEq, serde::Deserialize)]
pub(super) struct Host {
    /// Status by local forge name; only config-only kinds currently report here.
    #[serde(
        rename = "forge_status",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    forge_status: Option<std::collections::BTreeMap<String, String>>,
    #[serde(
        rename = "image_report",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    image_report: Option<ImageReport>,
    #[serde(
        rename = "cpu_pressure",
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    cpu_pressure: Option<Option<CpuPressure>>,
    #[serde(rename = "host")]
    host: String,
    #[serde(rename = "topology_source")]
    topology_source: String,
    #[serde(rename = "topology")]
    topology: Vec<HostTopologyCpu>,
    #[serde(rename = "disk")]
    disk: Vec<DiskSpace>,
    #[serde(
        rename = "disk_writes",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    disk_writes: Option<DiskWrites>,
    #[serde(rename = "tests_pool", deserialize_with = "required_option")]
    tests_pool: Option<PoolView>,
    #[serde(rename = "lent_pool", default, skip_serializing_if = "Option::is_none")]
    lent_pool: Option<PoolView>,
    #[serde(rename = "tla_cpus")]
    tla_cpus: Vec<u32>,
    #[serde(rename = "general_cpus")]
    general_cpus: Vec<u32>,
    #[serde(rename = "cpus")]
    cpus: Vec<Cpu>,
    #[serde(rename = "free_cpus")]
    free_cpus: Vec<u32>,
    #[serde(rename = "free_memory_mib")]
    free_memory_mib: u64,
    #[serde(rename = "usable_memory_mib")]
    usable_memory_mib: u64,
    #[serde(
        rename = "log_reserve_mib",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    log_reserve_mib: Option<u64>,
    #[serde(rename = "state", deserialize_with = "required_option")]
    state: Option<String>,
    #[serde(rename = "running")]
    running: Vec<Admission>,
    #[serde(rename = "frozen")]
    frozen: Vec<Admission>,
    #[serde(rename = "waiting")]
    waiting: Vec<Waiting>,
    #[serde(rename = "platform", default, skip_serializing_if = "Option::is_none")]
    platform: Option<String>,
    #[serde(rename = "kinds", default, skip_serializing_if = "Option::is_none")]
    kinds: Option<Vec<String>>,
    #[serde(rename = "available", default, skip_serializing_if = "Option::is_none")]
    available: Option<bool>,
    #[serde(rename = "load", default, skip_serializing_if = "Option::is_none")]
    load: Option<u64>,
}
