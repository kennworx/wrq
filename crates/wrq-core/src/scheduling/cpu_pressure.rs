use serde::{Deserialize, Serialize};

/// Latest host CPU pressure and load, from Linux procfs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CpuPressure {
    /// CPU PSI `some` 10-second moving average, as a percentage.
    pub avg10: f64,
    /// CPU PSI `some` 60-second moving average, as a percentage.
    pub avg60: f64,
    /// One-minute load average divided by the number of online host CPUs.
    pub load1_per_cpu: f64,
}
