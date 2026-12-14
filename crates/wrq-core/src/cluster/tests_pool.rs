//! Container jobs share the general CPUs and always use hard CPU quotas. TLA and Quint jobs
//! keep exclusive ids and never run on a pool CPU.

use serde::{ser::SerializeStruct, Deserialize, Serialize, Serializer};

use crate::host_config::CpuId;

/// The tests pool of a host config.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestsPool {
    /// The pool's CPU ids, ascending: the host's general CPUs.
    pub cpus: Vec<CpuId>,
}

/// What a job holds in the pool, recorded in its admission: the pool as it was when the job was
/// admitted, so a reload does not change a running job.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TestsShare {
    /// The pool's CPU ids, which are the cpuset of every container of the job.
    pub ids: Vec<CpuId>,
    /// The job's declared CPUs and quota.
    pub cpus: u32,
    /// Whether this share belongs to the lent pool rather than the tests pool.
    #[serde(default)]
    pub lent: bool,
}

impl Serialize for TestsShare {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut share = serializer.serialize_struct("TestsShare", 3 + usize::from(self.lent))?;
        share.serialize_field("ids", &self.ids)?;
        share.serialize_field("cpus", &self.cpus)?;
        // Private saved and runner admissions remain readable by the previous build.
        share.serialize_field("mode", "limit")?;
        if self.lent {
            share.serialize_field("lent", &self.lent)?;
        }
        share.end()
    }
}
