//! Restricted peer job intake, one-way receiver cutover, and data-only Compose validator (P6)
//! implementing `mdbook/reference/guest-job-sandbox.md`.

use serde::{
    de::{self, Deserializer, MapAccess, SeqAccess, Visitor},
    Deserialize, Serialize,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};
use wrq_api::peer::types::{Kind as PeerKind, Offer};

mod compose;
use compose::{parse_restricted_compose, safe_field, RawScratchMount};

/// Maximum offered Compose YAML document size in bytes (64 KiB).
pub const MAX_RESTRICTED_COMPOSE_BYTES: usize = 64 * 1024;
/// Maximum literal command arguments allowed in `services.job.command`.
pub const MAX_RESTRICTED_ARGS: usize = 128;
/// Maximum environment entries allowed in `services.job.environment`.
pub const MAX_RESTRICTED_ENV_VARS: usize = 64;
/// Maximum scratch volume declarations/mounts allowed.
pub const MAX_RESTRICTED_VOLUMES: usize = 16;
/// Maximum byte length of any single string scalar in a restricted Compose document.
pub const MAX_RESTRICTED_STRING_LEN: usize = 4096;

/// Per-receiver peer intake mode. Cutover from [`Self::Ordinary`] to [`Self::Restricted`] is
/// one-way once ordinary peer attempts have drained.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerIntakeMode {
    /// Initial trusted-peer intake (P4/P5).
    #[default]
    Ordinary,
    /// Post-cutover restricted guest intake (`mdbook/reference/guest-job-sandbox.md`); never falls back.
    Restricted,
}

/// Receiving operator's restricted intake policy: approved digest-pinned images per platform,
/// opted-in sandbox hosts, and peer job quota maxima.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestrictedIntakePolicy {
    /// Approved digest-pinned image references (`<registry>/<repo>@sha256:<64-hex>`) per platform.
    #[serde(default)]
    pub approved_images: BTreeMap<String, BTreeSet<String>>,
    /// Local host names verified by the operator to enforce the complete rootless sandbox.
    #[serde(default)]
    pub sandbox_hosts: BTreeSet<String>,
    /// Maximum CPUs permitted for a restricted peer job.
    pub max_cpus: u32,
    /// Maximum memory (MiB) permitted for a restricted peer job.
    pub max_memory_mib: u64,
    /// Maximum wall-clock timeout (seconds) permitted for a restricted peer job.
    pub max_timeout_secs: u64,
}

/// Checked scratch tmpfs mount binding declared in a restricted peer job.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckedScratchMount {
    /// Declared scratch volume name (`[A-Za-z0-9_-]+`).
    pub source: String,
    /// Container mount target directly under `/scratch/<name>`.
    pub target: String,
}

/// Fully validated restricted job values bound to an accepted peer attempt so execution and
/// recovery never reinterpret the offered Compose bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckedRestrictedJob {
    /// Approved, digest-pinned image reference.
    pub image: String,
    /// Non-empty literal argv beginning with an absolute executable path.
    pub command: Vec<String>,
    /// Literal container environment variables (no interpolation or host inheritance).
    pub environment: BTreeMap<String, String>,
    /// Checked `/scratch/<name>` tmpfs mounts.
    pub scratch_mounts: Vec<CheckedScratchMount>,
    /// Validated CPU quota.
    pub cpus: u32,
    /// Validated memory quota in MiB.
    pub memory_mib: u64,
    /// Validated wall-clock timeout cap in seconds.
    pub timeout_secs: u64,
}

/// Structured refusal naming only the offending field/location and rule (never echoing argument or
/// environment values, raw Compose output, or host paths).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestrictedRefusal {
    /// Field path or parse location (e.g. `services.job.privileged`).
    pub field: String,
    /// Bounded rule violation message.
    pub rule: String,
}

impl RestrictedRefusal {
    fn new(field: impl Into<String>, rule: impl Into<String>) -> Self {
        Self {
            field: field.into(),
            rule: rule.into(),
        }
    }

    /// Format as `<field>: <rule>` for bounded refusal reporting.
    #[must_use]
    pub fn message(&self) -> String {
        format!("{}: {}", self.field, self.rule)
    }
}

impl fmt::Display for RestrictedRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.field, self.rule)
    }
}

/// Validate a peer `Offer`, selected `host`, `timeout_secs`, and raw Compose YAML bytes against
/// `policy`, returning the immutable [`CheckedRestrictedJob`] or a sanitized [`RestrictedRefusal`].
pub fn validate_restricted_offer(
    offer: &Offer,
    host: &str,
    timeout_secs: u64,
    compose_bytes: &[u8],
    policy: &RestrictedIntakePolicy,
) -> std::result::Result<CheckedRestrictedJob, RestrictedRefusal> {
    if offer.kind != PeerKind::Container {
        return Err(RestrictedRefusal::new(
            "kind",
            "only container jobs are allowed in restricted intake",
        ));
    }
    if offer.source.privileged {
        return Err(RestrictedRefusal::new(
            "source.privileged",
            "privileged jobs are not allowed in restricted intake",
        ));
    }
    if !policy.sandbox_hosts.contains(host) {
        return Err(RestrictedRefusal::new(
            "host",
            "no eligible sandbox host available for restricted intake",
        ));
    }
    validate_quota(offer.cpus, offer.memory_mib, timeout_secs, policy)?;
    let parsed = parse_restricted_compose(compose_bytes)?;
    validate_image(&parsed.image, &offer.platform, policy)?;
    validate_command(&parsed.command)?;
    validate_environment(&parsed.environment)?;
    let scratch_mounts = validate_volumes(&parsed.declared_volumes, &parsed.mounts)?;
    Ok(CheckedRestrictedJob {
        image: parsed.image,
        command: parsed.command,
        environment: parsed.environment,
        scratch_mounts,
        cpus: offer.cpus,
        memory_mib: offer.memory_mib,
        timeout_secs,
    })
}

fn validate_quota(
    cpus: u32,
    memory_mib: u64,
    timeout_secs: u64,
    policy: &RestrictedIntakePolicy,
) -> std::result::Result<(), RestrictedRefusal> {
    if cpus == 0 || cpus > policy.max_cpus {
        return Err(RestrictedRefusal::new(
            "cpus",
            format!("must be between 1 and {}", policy.max_cpus),
        ));
    }
    if memory_mib == 0 || memory_mib > policy.max_memory_mib {
        return Err(RestrictedRefusal::new(
            "memory",
            format!("must be between 1 and {} MiB", policy.max_memory_mib),
        ));
    }
    if timeout_secs == 0 || timeout_secs > policy.max_timeout_secs {
        return Err(RestrictedRefusal::new(
            "timeout",
            format!("must be between 1 and {}s", policy.max_timeout_secs),
        ));
    }
    Ok(())
}

fn validate_image(
    image: &str,
    platform: &str,
    policy: &RestrictedIntakePolicy,
) -> std::result::Result<(), RestrictedRefusal> {
    if contains_interpolation(image) {
        return Err(RestrictedRefusal::new(
            "services.job.image",
            "interpolation syntax is not allowed",
        ));
    }
    if !is_digest_pinned_image(image) {
        return Err(RestrictedRefusal::new(
            "services.job.image",
            "must be a fully qualified digest-pinned image reference",
        ));
    }
    let approved = policy
        .approved_images
        .get(platform)
        .is_some_and(|set| set.contains(image));
    if !approved {
        return Err(RestrictedRefusal::new(
            "services.job.image",
            "image digest is not approved for this platform",
        ));
    }
    Ok(())
}

fn is_digest_pinned_image(image: &str) -> bool {
    if image.is_empty() || image.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((name_part, digest)) = image.split_once("@sha256:") else {
        return false;
    };
    if !name_part.contains('/') || name_part.starts_with('/') || name_part.ends_with('/') {
        return false;
    }
    digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn validate_command(command: &[String]) -> std::result::Result<(), RestrictedRefusal> {
    if command.is_empty() {
        return Err(RestrictedRefusal::new(
            "services.job.command",
            "must be a non-empty list of literal arguments",
        ));
    }
    if command.len() > MAX_RESTRICTED_ARGS {
        return Err(RestrictedRefusal::new(
            "services.job.command",
            "exceeds maximum argument count",
        ));
    }
    for (idx, arg) in command.iter().enumerate() {
        if arg.len() > MAX_RESTRICTED_STRING_LEN {
            return Err(RestrictedRefusal::new(
                format!("services.job.command[{idx}]"),
                "exceeds maximum string length",
            ));
        }
        if contains_interpolation(arg) {
            return Err(RestrictedRefusal::new(
                format!("services.job.command[{idx}]"),
                "interpolation syntax is not allowed",
            ));
        }
    }
    let exe = &command[0];
    if !exe.starts_with('/') || exe.len() < 2 || exe.contains("..") {
        return Err(RestrictedRefusal::new(
            "services.job.command[0]",
            "must begin with an absolute executable path",
        ));
    }
    Ok(())
}

fn validate_environment(
    env: &BTreeMap<String, String>,
) -> std::result::Result<(), RestrictedRefusal> {
    if env.len() > MAX_RESTRICTED_ENV_VARS {
        return Err(RestrictedRefusal::new(
            "services.job.environment",
            "exceeds maximum environment variable count",
        ));
    }
    for (key, value) in env {
        if !is_valid_env_name(key) {
            return Err(RestrictedRefusal::new(
                "services.job.environment",
                "invalid environment variable name",
            ));
        }
        if value.len() > MAX_RESTRICTED_STRING_LEN {
            return Err(RestrictedRefusal::new(
                safe_field("services.job.environment", key),
                "exceeds maximum string length",
            ));
        }
        if contains_interpolation(value) {
            return Err(RestrictedRefusal::new(
                safe_field("services.job.environment", key),
                "interpolation syntax is not allowed",
            ));
        }
    }
    Ok(())
}

fn validate_volumes(
    declared: &BTreeSet<String>,
    mounts: &[RawScratchMount],
) -> std::result::Result<Vec<CheckedScratchMount>, RestrictedRefusal> {
    if declared.len() > MAX_RESTRICTED_VOLUMES || mounts.len() > MAX_RESTRICTED_VOLUMES {
        return Err(RestrictedRefusal::new(
            "volumes",
            "exceeds maximum scratch volume count",
        ));
    }
    for name in declared {
        if !is_valid_scratch_name(name) {
            return Err(RestrictedRefusal::new(
                "volumes",
                "scratch volume name contains disallowed characters",
            ));
        }
    }
    let mut seen_sources = BTreeSet::new();
    let mut seen_targets = BTreeSet::new();
    let mut checked = Vec::with_capacity(mounts.len());
    for (idx, mount) in mounts.iter().enumerate() {
        if mount.kind != "volume" {
            return Err(RestrictedRefusal::new(
                format!("services.job.volumes[{idx}].type"),
                "must be \"volume\"",
            ));
        }
        if !is_valid_scratch_name(&mount.source) {
            return Err(RestrictedRefusal::new(
                format!("services.job.volumes[{idx}].source"),
                "contains disallowed characters",
            ));
        }
        if !declared.contains(&mount.source) {
            return Err(RestrictedRefusal::new(
                format!("services.job.volumes[{idx}].source"),
                "not declared in top-level volumes",
            ));
        }
        if !seen_sources.insert(mount.source.clone()) {
            return Err(RestrictedRefusal::new(
                format!("services.job.volumes[{idx}].source"),
                "scratch volume mounted more than once",
            ));
        }
        if !is_valid_scratch_target(&mount.target) {
            return Err(RestrictedRefusal::new(
                format!("services.job.volumes[{idx}].target"),
                "must be a direct child path under /scratch/",
            ));
        }
        if !seen_targets.insert(mount.target.clone()) {
            return Err(RestrictedRefusal::new(
                format!("services.job.volumes[{idx}].target"),
                "duplicate scratch mount target",
            ));
        }
        checked.push(CheckedScratchMount {
            source: mount.source.clone(),
            target: mount.target.clone(),
        });
    }
    if seen_sources.len() != declared.len() {
        return Err(RestrictedRefusal::new(
            "volumes",
            "declared top-level scratch volume is not mounted",
        ));
    }
    Ok(checked)
}

fn is_valid_env_name(name: &str) -> bool {
    if name.len() > 128 {
        return false;
    }
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn is_valid_scratch_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_valid_scratch_target(target: &str) -> bool {
    target
        .strip_prefix("/scratch/")
        .is_some_and(is_valid_scratch_name)
}

fn contains_interpolation(s: &str) -> bool {
    let bytes = s.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'$' {
            if let Some(&next) = bytes.get(i + 1) {
                if next == b'{' || next == b'$' || next.is_ascii_alphabetic() || next == b'_' {
                    return true;
                }
            }
        }
    }
    false
}
