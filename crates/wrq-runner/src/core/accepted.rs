//! The accept sequence: each start the runner accepts gets the next number of a counter that never
//! decreases, kept beside the accepted record in the runner's root (not in the attempt's state
//! directory, so it outlives a missing one). The coordinator echoes the highest number it has seen
//! in a reply as the coverage of its next snapshot; an accepted attempt with no local state whose
//! number is within the coverage and which the snapshot does not list is no longer protected from
//! the orphan sweep. No clock of either host is compared.

use crate::runner::{IoContext, Result};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

const NUMBERS: &str = "accepted-numbers.json";
const COVERAGE: &str = "snapshot-coverage.json";
const ACCEPTED: &str = "accepted-attempts.json";

/// The runner instance and the highest accept number it had given when it wrote a `runner-retain`
/// reply, or the same echoed back as the coverage of the coordinator's snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Coverage {
    /// The instance id of the runner that numbered the starts.
    pub instance: String,
    /// Every start numbered up to and including this was accepted before the reply.
    pub number: u64,
}

#[derive(Default, Serialize, Deserialize)]
struct Numbers {
    highest: u64,
    numbers: BTreeMap<String, u64>,
}

/// Read a JSON file of the root; an absent file reads as the default.
fn read_json<T: DeserializeOwned + Default>(root: &Path, name: &str) -> Result<T> {
    let path = root.join(name);
    match fs::read(&path).at("read accepted state", &path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error.into()),
    }
}

fn load(root: &Path) -> Result<Numbers> {
    read_json(root, NUMBERS)
}

fn save(root: &Path, numbers: &Numbers) -> Result<()> {
    fs::create_dir_all(root)?;
    let staging = root.join("accepted-numbers.new");
    fs::write(&staging, serde_json::to_vec(numbers)?)?;
    fs::rename(staging, root.join(NUMBERS))?;
    Ok(())
}

pub(crate) fn read_set(root: &Path, name: &str) -> Result<BTreeSet<String>> {
    read_json(root, name)
}

/// Number a start the runner accepts: its first number when it has one (a repeated start keeps
/// it), else the next. The caller holds the archive lock that serializes starts.
pub fn number_start(root: &Path, id: &str) -> Result<u64> {
    let mut numbers = load(root)?;
    if let Some(number) = numbers.numbers.get(id) {
        return Ok(*number);
    }
    numbers.highest += 1;
    numbers.numbers.insert(id.into(), numbers.highest);
    save(root, &numbers)?;
    Ok(numbers.highest)
}

/// The highest number given so far. First gives a number above every earlier one to each accepted
/// attempt that has none (a record from before the sequence), and forgets the numbers of attempts
/// no longer accepted; the counter itself never goes down.
pub fn highest_number(root: &Path) -> Result<u64> {
    let accepted = read_set(root, ACCEPTED)?;
    let mut numbers = load(root)?;
    let before = numbers.numbers.len();
    numbers.numbers.retain(|id, _| accepted.contains(id));
    let mut changed = numbers.numbers.len() != before;
    for id in accepted {
        if let std::collections::btree_map::Entry::Vacant(entry) = numbers.numbers.entry(id) {
            numbers.highest += 1;
            entry.insert(numbers.highest);
            changed = true;
        }
    }
    if changed {
        save(root, &numbers)?;
    }
    Ok(numbers.highest)
}

/// Keep the coverage of the snapshot just received, or forget the last one when it carries none.
pub fn save_coverage(root: &Path, coverage: Option<&Coverage>) -> Result<()> {
    let path = root.join(COVERAGE);
    let Some(coverage) = coverage else {
        return match fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        };
    };
    fs::create_dir_all(root)?;
    let staging = root.join("snapshot-coverage.new");
    fs::write(&staging, serde_json::to_vec(coverage)?)?;
    fs::rename(staging, path)?;
    Ok(())
}

/// The accepted attempts whose number the snapshot's coverage reaches. None when the snapshot has
/// no coverage, or the coverage names another instance (the root was lost and the counter began
/// again, so its numbers mean nothing here).
pub(crate) fn covered(root: &Path, instance: &str) -> Result<BTreeSet<String>> {
    let Some(coverage) = read_json::<Option<Coverage>>(root, COVERAGE)? else {
        return Ok(BTreeSet::new());
    };
    if coverage.instance != instance {
        return Ok(BTreeSet::new());
    }
    Ok(load(root)?
        .numbers
        .into_iter()
        .filter(|(_, number)| *number <= coverage.number)
        .map(|(id, _)| id)
        .collect())
}
