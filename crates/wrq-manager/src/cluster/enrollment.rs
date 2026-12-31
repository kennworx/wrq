//! Runtime elastic host enrollment, pluggable credential verification (GCE instance identity JWT
//! against cached Google JWKS), and durable enrolled-host membership across coordinator restarts.

use crate::pool_config::ElasticGroupConfig;
use anyhow::{bail, ensure, Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use iroh_base::EndpointId;
use ring::signature::{RsaPublicKeyComponents, RSA_PKCS1_2048_8192_SHA256};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use wrq_core::{HostConfig, JobKind};

/// Default Google public JWKS endpoint for verifying GCE instance identity JWTs.
pub const GOOGLE_JWKS_URL: &str = "https://www.googleapis.com/oauth2/v3/certs";
/// Expected JWT issuer for Google Compute Engine instance identity tokens.
pub const GOOGLE_JWT_ISSUER: &str = "https://accounts.google.com";
const JWKS_CACHE_TTL: Duration = Duration::from_secs(3600);
const JWKS_FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_IAT_FUTURE_SKEW_SECS: u64 = 60;

/// Verified cloud instance identity extracted from an enrollment credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedInstance {
    /// Cloud provider name (e.g. `"gce"`).
    pub provider: String,
    /// Cloud project identifier.
    pub project_id: String,
    /// Cloud zone name.
    pub zone: String,
    /// Cloud instance name used as the enrolled host's name.
    pub instance_name: String,
}

/// Pluggable verifier interface for elastic host enrollment credentials.
pub trait EnrollmentVerifier: Send + Sync {
    /// Verify `credential` for `expected_audience` at `now_secs` (Unix seconds).
    fn verify(
        &self,
        credential: &str,
        expected_audience: &str,
        now_secs: u64,
    ) -> Result<VerifiedInstance>;
}

#[derive(Clone)]
struct RsaJwk {
    n: Vec<u8>,
    e: Vec<u8>,
}

struct CachedJwks {
    keys: BTreeMap<String, RsaJwk>,
    fetched_at: Option<Instant>,
    static_only: bool,
}

/// Verifies RS256 Google Compute Engine instance identity JWTs against a cached JWKS.
pub struct GceJwtVerifier {
    jwks_url: String,
    cache: Mutex<CachedJwks>,
}

impl GceJwtVerifier {
    /// Create a verifier backed by Google's public JWKS endpoint with 1-hour caching.
    pub fn new() -> Self {
        Self::with_jwks_url(GOOGLE_JWKS_URL)
    }

    /// Create a verifier backed by a custom JWKS URL (for local tests or mirrors).
    pub fn with_jwks_url(jwks_url: impl Into<String>) -> Self {
        Self {
            jwks_url: jwks_url.into(),
            cache: Mutex::new(CachedJwks {
                keys: BTreeMap::new(),
                fetched_at: None,
                static_only: false,
            }),
        }
    }

    /// Create a verifier with a fixed JWKS JSON document (no network I/O).
    pub fn with_static_jwks(jwks_json: &str) -> Result<Self> {
        let keys = parse_jwks(jwks_json)?;
        Ok(Self {
            jwks_url: String::new(),
            cache: Mutex::new(CachedJwks {
                keys,
                fetched_at: Some(Instant::now()),
                static_only: true,
            }),
        })
    }

    fn resolve_key(&self, kid: &str) -> Result<RsaJwk> {
        {
            let guard = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let fresh = guard
                .fetched_at
                .is_some_and(|at| guard.static_only || at.elapsed() < JWKS_CACHE_TTL);
            if fresh {
                if let Some(key) = guard.keys.get(kid) {
                    return Ok(key.clone());
                }
                if guard.static_only {
                    bail!("unknown JWT key id {kid:?}");
                }
            }
        }
        let agent = ureq::AgentBuilder::new()
            .timeout(JWKS_FETCH_TIMEOUT)
            .build();
        let body = agent
            .get(&self.jwks_url)
            .call()
            .with_context(|| format!("fetch JWKS from {}", self.jwks_url))?
            .into_string()
            .context("read JWKS response body")?;
        let keys = parse_jwks(&body)?;
        let found = keys.get(kid).cloned();
        {
            let mut guard = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.keys = keys;
            guard.fetched_at = Some(Instant::now());
        }
        found.with_context(|| format!("unknown JWT key id {kid:?} after JWKS refresh"))
    }
}

impl Default for GceJwtVerifier {
    fn default() -> Self {
        Self::new()
    }
}

impl EnrollmentVerifier for GceJwtVerifier {
    fn verify(
        &self,
        credential: &str,
        expected_audience: &str,
        now_secs: u64,
    ) -> Result<VerifiedInstance> {
        let mut parts = credential.split('.');
        let (Some(header_b64), Some(payload_b64), Some(sig_b64), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            bail!("invalid JWT format: expected three dot-separated segments");
        };
        let header: JwtHeader = decode_b64_json(header_b64).context("decode JWT header")?;
        ensure!(
            header.alg == "RS256",
            "unsupported JWT algorithm {:?}",
            header.alg
        );
        ensure!(!header.kid.is_empty(), "JWT header missing kid");
        let jwk = self.resolve_key(&header.kid)?;
        let signature = URL_SAFE_NO_PAD
            .decode(sig_b64)
            .context("decode JWT signature")?;
        let signing_input = format!("{header_b64}.{payload_b64}");
        RsaPublicKeyComponents {
            n: &jwk.n,
            e: &jwk.e,
        }
        .verify(
            &RSA_PKCS1_2048_8192_SHA256,
            signing_input.as_bytes(),
            &signature,
        )
        .map_err(|_| anyhow::anyhow!("JWT signature verification failed"))?;

        let claims: GceJwtClaims = decode_b64_json(payload_b64).context("decode JWT claims")?;
        ensure!(
            claims.iss == GOOGLE_JWT_ISSUER,
            "JWT issuer mismatch: expected {GOOGLE_JWT_ISSUER:?}, got {:?}",
            claims.iss
        );
        ensure!(
            claims.aud == expected_audience,
            "JWT audience mismatch: expected {expected_audience:?}, got {:?}",
            claims.aud
        );
        ensure!(claims.exp > now_secs, "JWT expired");
        ensure!(
            claims.iat <= now_secs.saturating_add(MAX_IAT_FUTURE_SKEW_SECS),
            "JWT issued in the future"
        );
        let ce = claims.google.compute_engine;
        ensure!(
            !ce.project_id.is_empty() && !ce.zone.is_empty() && !ce.instance_name.is_empty(),
            "JWT missing compute_engine project_id, zone, or instance_name"
        );
        Ok(VerifiedInstance {
            provider: "gce".to_owned(),
            project_id: ce.project_id,
            zone: ce.zone,
            instance_name: ce.instance_name,
        })
    }
}

#[derive(Deserialize)]
struct JwtHeader {
    alg: String,
    #[serde(default)]
    kid: String,
}

#[derive(Deserialize)]
struct GceJwtClaims {
    #[serde(default)]
    iss: String,
    aud: String,
    exp: u64,
    #[serde(default)]
    iat: u64,
    google: GoogleClaim,
}

#[derive(Deserialize)]
struct GoogleClaim {
    compute_engine: ComputeEngineClaim,
}

#[derive(Deserialize)]
struct ComputeEngineClaim {
    project_id: String,
    zone: String,
    instance_name: String,
}

#[derive(Deserialize)]
struct JwksDocument {
    keys: Vec<JwkEntry>,
}

#[derive(Deserialize)]
struct JwkEntry {
    kid: String,
    kty: String,
    #[serde(default)]
    n: String,
    #[serde(default)]
    e: String,
}

fn parse_jwks(raw: &str) -> Result<BTreeMap<String, RsaJwk>> {
    let doc: JwksDocument = serde_json::from_str(raw).context("parse JWKS JSON")?;
    let mut keys = BTreeMap::new();
    for entry in doc.keys {
        if entry.kty != "RSA" || entry.kid.is_empty() || entry.n.is_empty() || entry.e.is_empty() {
            continue;
        }
        let n = URL_SAFE_NO_PAD
            .decode(&entry.n)
            .with_context(|| format!("decode JWK modulus for kid {:?}", entry.kid))?;
        let e = URL_SAFE_NO_PAD
            .decode(&entry.e)
            .with_context(|| format!("decode JWK exponent for kid {:?}", entry.kid))?;
        keys.insert(entry.kid, RsaJwk { n, e });
    }
    ensure!(!keys.is_empty(), "JWKS contains no usable RSA keys");
    Ok(keys)
}

fn decode_b64_json<T: serde::de::DeserializeOwned>(segment: &str) -> Result<T> {
    let bytes = URL_SAFE_NO_PAD.decode(segment)?;
    Ok(serde_json::from_slice(&bytes)?)
}

/// Lifecycle phase of a runtime-enrolled elastic host (matches `models/elastic-scale-in`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElasticHostPhase {
    /// Host is enrolled and eligible for new placements.
    #[default]
    Serving,
    /// Host is draining for scale-in: receives zero new placements while existing work finishes.
    Draining,
    /// Host has zero active attempts, unsettled placements, and pinned checkpoints; ready for deletion.
    Removable,
    /// Host was preempted or lost contact past fence; ready for cleanup and deletion.
    Lost,
    /// Host has been removed from the pool and its identity revoked.
    Departed,
}

/// Durable record of one runtime-enrolled elastic host persisted in coordinator state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EnrolledHost {
    /// Enrolled host name (derived from the cloud instance name).
    pub host: String,
    /// Name of the `[[elastic]]` group this host belongs to.
    pub group: String,
    /// Bound runner endpoint identity (`EndpointId` string).
    pub endpoint_id: String,
    /// Container platform from the group config.
    pub platform: String,
    /// Allowed job kinds from the group config.
    pub kinds: Vec<JobKind>,
    /// Capacity template from the group config.
    #[serde(with = "wrq_core::stored_host_config")]
    pub host_config: HostConfig,
    /// Unix timestamp (seconds) when the host enrolled.
    pub enrolled_at_secs: u64,
    /// Whether this host has cleanly departed (refuses future reconnects and placements).
    #[serde(default)]
    pub departed: bool,
    /// Current scale-in lifecycle phase (`departed == true` always implies `Departed`).
    #[serde(default)]
    pub phase: ElasticHostPhase,
}

impl EnrolledHost {
    /// Effective lifecycle phase, treating legacy `departed: true` records as `Departed`.
    #[must_use]
    pub fn effective_phase(&self) -> ElasticHostPhase {
        if self.departed {
            ElasticHostPhase::Departed
        } else {
            self.phase
        }
    }
}

/// Durable registry of runtime-enrolled elastic hosts persisted across coordinator restarts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EnrolledHosts {
    /// Enrolled hosts keyed by host (cloud instance) name.
    #[serde(default)]
    pub hosts: BTreeMap<String, EnrolledHost>,
}

impl EnrolledHosts {
    /// Whether no elastic hosts have been recorded.
    pub fn is_empty(&self) -> bool {
        self.hosts.is_empty()
    }

    /// Enroll or re-admit an elastic host after credential verification.
    pub fn enroll(
        &mut self,
        groups: &[ElasticGroupConfig],
        instance: &VerifiedInstance,
        endpoint_id: EndpointId,
        now_secs: u64,
    ) -> Result<EnrolledHost> {
        let group = groups
            .iter()
            .find(|g| {
                g.provider == instance.provider
                    && g.project == instance.project_id
                    && g.allows_zone(&instance.zone)
            })
            .with_context(|| {
                format!(
                    "no elastic group matches provider {:?}, project {:?}, zone {:?}",
                    instance.provider, instance.project_id, instance.zone
                )
            })?;
        let id_str = endpoint_id.to_string();
        if let Some(existing) = self.hosts.get(&instance.instance_name) {
            ensure!(
                existing.effective_phase() != ElasticHostPhase::Departed,
                "elastic host `{}` has already departed",
                instance.instance_name
            );
            ensure!(
                existing.endpoint_id == id_str,
                "elastic host `{}` identity mismatch: already bound to {}",
                instance.instance_name,
                existing.endpoint_id
            );
            return Ok(existing.clone());
        }
        ensure!(
            !self.hosts.values().any(|existing| {
                existing.effective_phase() != ElasticHostPhase::Departed
                    && existing.endpoint_id == id_str
            }),
            "runner endpoint identity {id_str} is already bound to another host"
        );
        let record = EnrolledHost {
            host: instance.instance_name.clone(),
            group: group.name.clone(),
            endpoint_id: id_str,
            platform: group.platform.clone(),
            kinds: group.kinds.clone(),
            host_config: group.host_template.clone(),
            enrolled_at_secs: now_secs,
            departed: false,
            phase: ElasticHostPhase::Serving,
        };
        self.hosts
            .insert(instance.instance_name.clone(), record.clone());
        Ok(record)
    }

    /// Transition an active enrolled host into `Draining` (idempotent if already `Draining`).
    pub fn start_drain(&mut self, host: &str) -> Result<()> {
        let entry = self
            .hosts
            .get_mut(host)
            .with_context(|| format!("unknown enrolled host `{host}`"))?;
        ensure!(
            matches!(
                entry.effective_phase(),
                ElasticHostPhase::Serving | ElasticHostPhase::Draining
            ),
            "cannot drain elastic host `{host}` from phase {:?}",
            entry.effective_phase()
        );
        entry.phase = ElasticHostPhase::Draining;
        Ok(())
    }

    /// Return a `Draining` enrolled host to `Serving` when demand returns.
    pub fn cancel_drain(&mut self, host: &str) -> Result<()> {
        let entry = self
            .hosts
            .get_mut(host)
            .with_context(|| format!("unknown enrolled host `{host}`"))?;
        ensure!(
            entry.effective_phase() == ElasticHostPhase::Draining,
            "cannot cancel drain on elastic host `{host}` from phase {:?}",
            entry.effective_phase()
        );
        entry.phase = ElasticHostPhase::Serving;
        Ok(())
    }

    /// Transition a `Draining` enrolled host into `Removable` once its work is empty.
    pub fn mark_removable(&mut self, host: &str) -> Result<()> {
        let entry = self
            .hosts
            .get_mut(host)
            .with_context(|| format!("unknown enrolled host `{host}`"))?;
        ensure!(
            entry.effective_phase() == ElasticHostPhase::Draining,
            "cannot mark elastic host `{host}` removable from phase {:?}",
            entry.effective_phase()
        );
        entry.phase = ElasticHostPhase::Removable;
        Ok(())
    }

    /// Transition a `Serving`, `Draining`, or `Removable` enrolled host into `Lost` after
    /// preemption or contact loss (matches `models/elastic-scale-in`).
    pub fn mark_lost(&mut self, host: &str) -> Result<()> {
        let entry = self
            .hosts
            .get_mut(host)
            .with_context(|| format!("unknown enrolled host `{host}`"))?;
        ensure!(
            matches!(
                entry.effective_phase(),
                ElasticHostPhase::Serving
                    | ElasticHostPhase::Draining
                    | ElasticHostPhase::Removable
            ),
            "cannot mark elastic host `{host}` lost from phase {:?}",
            entry.effective_phase()
        );
        entry.phase = ElasticHostPhase::Lost;
        Ok(())
    }

    /// Mark an enrolled host as cleanly departed so it cannot reconnect or receive placements.
    pub fn depart(&mut self, host: &str) -> Result<Option<EndpointId>> {
        let entry = self
            .hosts
            .get_mut(host)
            .with_context(|| format!("unknown enrolled host `{host}`"))?;
        entry.departed = true;
        entry.phase = ElasticHostPhase::Departed;
        let parsed = entry.endpoint_id.parse::<EndpointId>().ok();
        Ok(parsed)
    }

    /// Active (non-departed) runner endpoint identities mapped to their bound host names.
    pub fn active_identities(&self) -> BTreeMap<EndpointId, String> {
        self.hosts
            .values()
            .filter(|entry| entry.effective_phase() != ElasticHostPhase::Departed)
            .filter_map(|entry| {
                entry
                    .endpoint_id
                    .parse::<EndpointId>()
                    .ok()
                    .map(|id| (id, entry.host.clone()))
            })
            .collect()
    }

    /// Whether `host` is a currently active (non-departed) enrolled elastic host.
    pub fn is_active(&self, host: &str) -> bool {
        self.hosts
            .get(host)
            .is_some_and(|entry| entry.effective_phase() != ElasticHostPhase::Departed)
    }
}

/// Runtime enrollment authority shared between the coordinator loop and the iroh runner hub.
pub struct EnrollmentAuthority {
    groups: Vec<ElasticGroupConfig>,
    spill_order: Vec<crate::pool_config::SpillDestination>,
    static_hosts: std::collections::BTreeSet<String>,
    verifier: Arc<dyn EnrollmentVerifier>,
    state: Arc<Mutex<EnrolledHosts>>,
    audience: String,
}

impl EnrollmentAuthority {
    /// Build a runtime enrollment authority for `groups` using `verifier` and `audience`.
    pub fn new(
        groups: Vec<ElasticGroupConfig>,
        static_hosts: std::collections::BTreeSet<String>,
        verifier: Arc<dyn EnrollmentVerifier>,
        initial: EnrolledHosts,
        audience: String,
    ) -> Self {
        Self {
            groups,
            spill_order: crate::pool_config::default_spill_order(),
            static_hosts,
            verifier,
            state: Arc::new(Mutex::new(initial)),
            audience,
        }
    }

    /// Attach the configured `spill_order` from `pool.toml` to this enrollment authority.
    #[must_use]
    pub fn with_spill_order(
        mut self,
        spill_order: Vec<crate::pool_config::SpillDestination>,
    ) -> Self {
        self.spill_order = spill_order;
        self
    }

    /// Configured `spill_order` governing whether waiting jobs spill to elastic groups.
    #[must_use]
    pub fn spill_order(&self) -> &[crate::pool_config::SpillDestination] {
        &self.spill_order
    }

    /// Verify `credential` and bind `remote_id` to the verified cloud instance name.
    pub fn enroll_connecting_runner(
        &self,
        remote_id: EndpointId,
        claimed_host: &str,
        credential: &str,
        now_secs: u64,
    ) -> Result<EnrolledHost> {
        let instance = self.verifier.verify(credential, &self.audience, now_secs)?;
        ensure!(
            claimed_host.is_empty() || claimed_host == instance.instance_name,
            "runner claimed host {claimed_host:?} but credential is for {:?}",
            instance.instance_name
        );
        ensure!(
            !self.static_hosts.contains(&instance.instance_name),
            "elastic host {:?} collides with a configured static host",
            instance.instance_name
        );
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.enroll(&self.groups, &instance, remote_id, now_secs)
    }

    /// Look up an enrolled host record (active or departed) by name.
    pub fn host_record(&self, host: &str) -> Option<EnrolledHost> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.hosts.get(host).cloned()
    }

    /// Configured `[[elastic]]` groups managed by this enrollment authority.
    #[must_use]
    pub fn groups(&self) -> &[ElasticGroupConfig] {
        &self.groups
    }

    /// Snapshot current durable enrollment state for persistence in `Manager::state`.
    pub fn snapshot(&self) -> EnrolledHosts {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Update an enrolled host's lifecycle phase in the shared authority so snapshots stay in sync.
    /// Already-departed hosts cannot be un-departed.
    pub fn set_phase(&self, host: &str, phase: ElasticHostPhase) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(entry) = guard.hosts.get_mut(host) {
            if entry.effective_phase() != ElasticHostPhase::Departed {
                entry.phase = phase;
                entry.departed = phase == ElasticHostPhase::Departed;
            }
        }
    }

    /// Mark an enrolled host departed and return its revoked `EndpointId`.
    pub fn depart(&self, host: &str) -> Result<Option<EndpointId>> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .depart(host)
    }

    /// Active (non-departed) enrolled runner identities.
    pub fn active_identities(&self) -> BTreeMap<EndpointId, String> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .active_identities()
    }
}

pub(crate) fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}
