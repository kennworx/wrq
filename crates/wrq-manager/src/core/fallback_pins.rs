//! The launcher and the build pruner share the known-good list in the startup history.
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

/// The state volume's launcher startup history, including its `good` list.
pub const STARTUP_FALLBACK_FILE: &str = "startup-fallback.json";

/// The last two distinct pin-aware builds the launcher has observed staying ready.
#[derive(Default, Deserialize, Serialize)]
#[serde(transparent)]
pub struct FallbackPins(Vec<String>);

impl FallbackPins {
    /// Enroll a healthy volume build using its own `version --check` facts.
    /// A legacy build must not enter the known-good fallback list.
    pub fn enroll(&mut self, version: &str, facts: &crate::Facts) {
        if !facts.retention_pins {
            return;
        }
        self.0.retain(|name| name != version);
        self.0.insert(0, version.to_owned());
        self.0.truncate(2);
    }

    /// Whether this version is kept by the launcher's known-good list.
    #[must_use]
    pub fn contains(&self, version: &str) -> bool {
        self.0.iter().any(|name| name == version)
    }
}

/// Whether a volume candidate must honor the launcher’s known-good build pins.
///
/// # Errors
/// A present but unreadable or malformed history cannot prove that there are no pins.
pub fn fallback_pins_require_support(root: &Path) -> io::Result<bool> {
    Ok(!read(root)?.0.is_empty())
}

pub(crate) fn read(root: &Path) -> io::Result<FallbackPins> {
    let bytes = match fs::read(root.join(STARTUP_FALLBACK_FILE)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(FallbackPins::default()),
        Err(error) => return Err(error),
    };
    // A struct variant accepts only a named field and rejects duplicate `good` keys.
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum History {
        Object { good: FallbackPins },
    }
    let History::Object { good } = serde_json::from_slice(&bytes)?;
    Ok(good)
}
