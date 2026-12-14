//! The compose project name of an attempt, as short as Docker's names allow: Docker shows it in the
//! name of every container, network, volume and built image of the job.

use crate::runner::Result;

/// The characters of the job id the name starts with.
const PREFIX: usize = 8;

/// `wrq-<first 8 characters of the job id>`, then `-<attempt>` for an attempt id (`<job>-<n>`).
/// While `taken` says the name is in use, the prefix grows by a character; once the whole id is
/// taken (a short test id, or the same id on another runner), `_2`, `_3`, … follow it.
pub(crate) fn short(id: &str, mut taken: impl FnMut(&str) -> Result<bool>) -> Result<String> {
    let (job, attempt) = id
        .split_once('-')
        .map_or((id, String::new()), |(job, n)| (job, format!("-{n}")));
    let prefixes = (PREFIX..job.len()).filter_map(|length| job.get(..length));
    for prefix in prefixes.chain([job]) {
        let name = format!("wrq-{prefix}{attempt}");
        if !taken(&name)? {
            return Ok(name);
        }
    }
    let mut number = 2_u32;
    loop {
        let name = format!("wrq-{job}{attempt}_{number}");
        if !taken(&name)? {
            return Ok(name);
        }
        number += 1;
    }
}
