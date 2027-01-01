//! Durable claims for prepared images at the Compose start boundary.
use crate::runner::{Error, Result};
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::Write as _,
    path::{Path, PathBuf},
};

/// Runner-issued identity of one readiness reply, scoped to its runner instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimToken {
    pub(crate) instance: String,
    pub(crate) number: u64,
}

impl ClaimToken {
    /// The persistent runner identity that issued this token.
    #[must_use]
    pub fn instance(&self) -> &str {
        &self.instance
    }
}

/// A claim's durable lifecycle. Starting requires positive settlement evidence before release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClaimPhase {
    /// Published readiness not yet handed to a start.
    Ready,
    /// Handed to a start; Docker may still be creating containers.
    Starting,
    /// No longer protects the image. Its token cannot be used again.
    Released,
}

/// One attempt's claim over a map of Compose build keys to inspected image ids.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImageClaim {
    /// The exact readiness reply this record belongs to.
    pub token: ClaimToken,
    /// Its persisted lifecycle phase.
    pub phase: ClaimPhase,
    /// Image ids by build key, including the declared base service if present.
    pub images: BTreeMap<String, String>,
}

/// The runner's claims and the high-water mark a coverage reply can acknowledge.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ClaimSnapshot {
    /// Highest token number issued by this store, including released claims.
    pub number: u64,
    /// Active claims by attempt id and at most one record of a release.
    pub claims: BTreeMap<String, ImageClaim>,
}

impl ClaimSnapshot {
    fn write(&self, db: &rusqlite::Connection) -> rusqlite::Result<()> {
        db.execute_batch(
            "CREATE TABLE watermark (
                singleton INTEGER PRIMARY KEY CHECK(singleton=1),
                issued INTEGER NOT NULL, claim_count INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE claim (
                attempt TEXT PRIMARY KEY, instance TEXT NOT NULL, number INTEGER NOT NULL UNIQUE,
                phase TEXT NOT NULL CHECK(phase IN ('ready','starting','released')),
                image_count INTEGER NOT NULL
            ) STRICT;
            CREATE TABLE claimed_image (
                attempt TEXT NOT NULL REFERENCES claim(attempt), build_key TEXT NOT NULL,
                image_id TEXT NOT NULL, PRIMARY KEY(attempt,build_key)
            ) STRICT, WITHOUT ROWID;",
        )?;
        db.execute(
            "INSERT INTO watermark VALUES (1,?,?)",
            params![self.number.cast_signed(), self.claims.len()],
        )?;
        let mut claim = db.prepare("INSERT INTO claim VALUES (?,?,?,?,?)")?;
        let mut image = db.prepare("INSERT INTO claimed_image VALUES (?,?,?)")?;
        for (attempt, record) in &self.claims {
            let phase = match record.phase {
                ClaimPhase::Ready => "ready",
                ClaimPhase::Starting => "starting",
                ClaimPhase::Released => "released",
            };
            claim.execute(params![
                attempt,
                record.token.instance,
                record.token.number.cast_signed(),
                phase,
                record.images.len()
            ])?;
            for (key, id) in &record.images {
                image.execute(params![attempt, key, id])?;
            }
        }
        Ok(())
    }

    fn read(db: &rusqlite::Connection) -> rusqlite::Result<Self> {
        // Missing rows must not silently turn a protected image into a deletion candidate.
        let (number, count) = db.query_row(
            "SELECT issued, claim_count FROM watermark WHERE singleton=1",
            [],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?.cast_unsigned(),
                    row.get::<_, usize>(1)?,
                ))
            },
        )?;
        let mut claims = BTreeMap::new();
        let mut query =
            db.prepare("SELECT attempt, instance, number, phase, image_count FROM claim")?;
        let mut by_attempt =
            db.prepare("SELECT build_key, image_id FROM claimed_image WHERE attempt=?")?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let attempt: String = row.get(0)?;
            let token = ClaimToken {
                instance: row.get(1)?,
                number: row.get::<_, i64>(2)?.cast_unsigned(),
            };
            let phase = match row.get_ref(3)?.as_str()? {
                "ready" => ClaimPhase::Ready,
                "starting" => ClaimPhase::Starting,
                "released" => ClaimPhase::Released,
                _ => return Err(rusqlite::Error::InvalidQuery),
            };
            let images = by_attempt
                .query_map([&attempt], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<BTreeMap<String, String>>>()?;
            if token.number == 0
                || token.number > number
                || images.len() != row.get::<_, usize>(4)?
                || (phase == ClaimPhase::Released && !images.is_empty())
                || images.values().any(|id| {
                    !id.strip_prefix("sha256:")
                        .is_some_and(crate::image_build::build_key)
                })
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
            claims.insert(
                attempt,
                ImageClaim {
                    token,
                    phase,
                    images,
                },
            );
        }
        if claims.len() != count {
            return Err(rusqlite::Error::InvalidQuery);
        }
        Ok(Self { number, claims })
    }
}

/// Result of trying to reserve an image for removal.
#[derive(Debug, PartialEq, Eq)]
pub enum Removal {
    /// Removal has not been enabled.
    NotYet,
    /// A Ready or Starting claim protects this image.
    Claimed,
    /// The supplied removal operation succeeded.
    Removed,
}

fn is_claimed(snapshot: &ClaimSnapshot, id: &str) -> bool {
    snapshot.claims.values().any(|claim| {
        claim.phase != ClaimPhase::Released && claim.images.values().any(|image| image == id)
    })
}

/// Store for one runner instance. All transitions and image removal share one file lock.
#[derive(Clone)]
pub struct Claims {
    root: PathBuf,
    instance: String,
}

impl Claims {
    pub(crate) fn new(root: &Path, instance: &str) -> Self {
        Self {
            root: root.into(),
            instance: instance.into(),
        }
    }

    pub(crate) fn open_lock(&self) -> Result<fs::File> {
        Ok(fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join("image-claims.lock"))?)
    }

    fn load(&self) -> Result<ClaimSnapshot> {
        match crate::snapshot_db::load(&self.root.join("image-claims.sqlite"), ClaimSnapshot::read)
        {
            Ok(snapshot) => Ok(snapshot),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(ClaimSnapshot::default())
            }
            Err(error) => Err(error.into()),
        }
    }

    fn save(&self, snapshot: &ClaimSnapshot) -> Result<()> {
        crate::snapshot_db::publish(&self.root.join("image-claims.sqlite"), |db| {
            snapshot.write(db)
        })?;
        Ok(())
    }

    /// Read the durable claims without assuming a missing container settles a start.
    pub fn snapshot(&self) -> Result<ClaimSnapshot> {
        let lock = self.open_lock()?;
        lock.lock()?;
        self.load()
    }

    /// Watermark of issued claims, separate from accepted-start coverage.
    pub fn coverage(&self) -> Result<ClaimToken> {
        Ok(ClaimToken {
            instance: self.instance.clone(),
            number: self.snapshot()?.number,
        })
    }

    /// Retire omitted Ready claims covered by the runner's acknowledged watermark.
    /// The snapshot must retain claims for any still-pending readiness reply or start.
    pub fn reconcile(
        &self,
        coverage: &ClaimToken,
        retained: &BTreeMap<String, ClaimToken>,
    ) -> Result<usize> {
        self.retire_ready(|id, claim, number| {
            coverage.instance == claim.token.instance
                && coverage.number <= number
                && claim.token.number <= coverage.number
                && retained.get(id) != Some(&claim.token)
        })
    }

    pub(crate) fn retire_ready_on_open(&self) -> Result<usize> {
        self.retire_ready(|_, _, _| true)
    }

    fn retire_ready(&self, retire: impl Fn(&str, &ImageClaim, u64) -> bool) -> Result<usize> {
        let lock = self.open_lock()?;
        lock.lock()?;
        let mut snapshot = self.load()?;
        let before = snapshot.claims.len();
        snapshot.claims.retain(|id, claim| {
            claim.phase != ClaimPhase::Ready || !retire(id, claim, snapshot.number)
        });
        let retired = before - snapshot.claims.len();
        if retired != 0 {
            self.save(&snapshot)?;
            eprintln!("wrq: retired {retired} prepared image readiness claims");
        }
        Ok(retired)
    }

    /// Inspect prepared job images under the removal lock and publish an exact readiness token.
    /// The inspector must verify the tag and, for ordinary builds, the runner's ownership labels.
    pub fn ready(
        &self,
        attempt: &str,
        inspect: impl FnOnce() -> Result<BTreeMap<String, String>>,
    ) -> Result<ClaimToken> {
        let lock = self.open_lock()?;
        lock.lock()?;
        let mut snapshot = self.load()?;
        if snapshot
            .claims
            .get(attempt)
            .is_some_and(|claim| claim.phase == ClaimPhase::Starting)
        {
            return Err(Error::Invalid(
                "image claim already handed to a start".into(),
            ));
        }
        let images = inspect()?;
        for id in images.values() {
            let marker = self.sweep_marker(id)?;
            if marker.try_exists()? {
                return Err(Error::Invalid(format!(
                    "image {id} has an unsettled sweep removal ({})",
                    marker.display()
                )));
            }
        }
        snapshot.number = snapshot
            .number
            .checked_add(1)
            .ok_or_else(|| Error::Invalid("image claim numbers exhausted".into()))?;
        let token = ClaimToken {
            instance: self.instance.clone(),
            number: snapshot.number,
        };
        snapshot.claims.insert(
            attempt.into(),
            ImageClaim {
                token: token.clone(),
                phase: ClaimPhase::Ready,
                images,
            },
        );
        self.save(&snapshot)?;
        Ok(token)
    }

    /// Reinspect before create and durably hand the exact token to a start.
    /// The lock covers inspect through persistence; after it unlocks, Starting protects the ids
    /// until the caller has evidence create settled and explicitly releases the claim.
    pub fn begin(
        &self,
        attempt: &str,
        token: &ClaimToken,
        inspect: impl FnOnce() -> Result<BTreeMap<String, String>>,
    ) -> Result<bool> {
        self.begin_with(attempt, token, inspect, || Ok(()))
    }

    fn begin_with(
        &self,
        attempt: &str,
        token: &ClaimToken,
        inspect: impl FnOnce() -> Result<BTreeMap<String, String>>,
        persist_attempt: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        self.transition(
            attempt,
            token,
            ClaimPhase::Ready,
            ClaimPhase::Starting,
            |claim| {
                if claim.images != inspect()? {
                    return Ok(false);
                }
                // Publish the recovery record before Starting. No create can run until both writes succeed.
                persist_attempt()?;
                Ok(true)
            },
        )
    }

    /// Release only the matching token in the expected phase. Starting callers must first prove
    /// create has settled; neither an absent container nor the age of a record is that proof.
    pub fn release(&self, attempt: &str, token: &ClaimToken, phase: ClaimPhase) -> Result<bool> {
        self.transition(attempt, token, phase, ClaimPhase::Released, |_| Ok(true))
    }

    fn transition(
        &self,
        attempt: &str,
        token: &ClaimToken,
        from: ClaimPhase,
        to: ClaimPhase,
        check: impl FnOnce(&ImageClaim) -> Result<bool>,
    ) -> Result<bool> {
        let lock = self.open_lock()?;
        lock.lock()?;
        let mut snapshot = self.load()?;
        let Some(claim) = snapshot.claims.get_mut(attempt).filter(|claim| {
            token.instance == self.instance
                && claim.token == *token
                && claim.phase == from
                && from != ClaimPhase::Released
        }) else {
            return Ok(false);
        };
        if !check(claim)? {
            return Ok(false);
        }
        claim.phase = to;
        let released = if to == ClaimPhase::Released {
            let images = std::mem::take(&mut claim.images);
            // Keep the latest release, not completed history. The counter is independent.
            snapshot
                .claims
                .retain(|id, claim| id == attempt || claim.phase != ClaimPhase::Released);
            Some(images)
        } else {
            None
        };
        self.save(&snapshot)?;
        if let Some(images) = released {
            eprintln!(
                "wrq: released prepared image claim for {attempt}: {} build keys, image ids {:?}",
                images.len(),
                images.values().collect::<Vec<_>>()
            );
        }
        Ok(true)
    }

    /// Gate for guarded removal. This slice cannot invoke the supplied operation in production.
    pub fn remove(&self, id: &str, remove: impl FnOnce() -> Result<()>) -> Result<Removal> {
        self.remove_if_enabled(id, false, remove)
    }

    fn remove_if_enabled(
        &self,
        id: &str,
        enabled: bool,
        remove: impl FnOnce() -> Result<()>,
    ) -> Result<Removal> {
        if !enabled {
            return Ok(Removal::NotYet);
        }
        let lock = self.open_lock()?;
        lock.lock()?;
        self.remove_unclaimed(id, remove)
    }

    /// Run one deletion under the sweep reservation, or skip a protected ID.
    pub(crate) fn with_sweep_removal<T>(
        &self,
        id: &str,
        remove: impl FnOnce() -> Result<T>,
    ) -> Result<Option<T>> {
        let lock = self.open_lock()?;
        lock.lock()?;
        let marker = self.sweep_marker(id)?;
        if marker.try_exists()? || is_claimed(&self.load()?, id) {
            return Ok(None);
        }
        self.reserve_sweep_batch(std::iter::once(marker.as_path()))?;
        drop(lock);
        let result = remove()?;
        fs::remove_file(marker)?;
        Ok(Some(result))
    }

    /// Returns false only when the claim lock is busy and the caller may retry.
    pub(crate) fn sweep_unclaimed(
        &self,
        id: &str,
        remove: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        self.sweep_unclaimed_guarded(id, (), remove)
    }

    pub(crate) fn ensure_not_sweep_reserved(&self, id: &str) -> Result<()> {
        if self.sweep_marker(id)?.try_exists()? {
            return Err(Error::Invalid(format!(
                "image {id} has an unsettled sweep removal"
            )));
        }
        Ok(())
    }

    pub(crate) fn sweep_unclaimed_guarded(
        &self,
        id: &str,
        registration: impl Sized,
        remove: impl FnOnce() -> Result<()>,
    ) -> Result<bool> {
        let lock = self.open_lock()?;
        let marker = self.sweep_marker(id)?;
        match lock.try_lock() {
            Ok(()) => (),
            Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
            Err(std::fs::TryLockError::Error(error)) => return Err(error.into()),
        }
        if marker.try_exists()? || is_claimed(&self.load()?, id) {
            return Ok(true);
        }
        // Once persisted, the per-ID marker fences new claims without blocking other IDs.
        self.reserve_sweep_batch(std::iter::once(marker.as_path()))?;
        drop(lock);
        drop(registration);
        match remove() {
            Ok(()) => fs::remove_file(&marker)?,
            Err(error) => eprintln!(
                "wrq: image {id} sweep removal unsettled ({}): {error}",
                marker.display()
            ),
        }
        Ok(true)
    }

    pub(crate) fn sweep_candidates(&self, ids: &[String]) -> Result<Vec<(String, PathBuf)>> {
        let snapshot = self.load()?;
        ids.iter()
            .filter_map(|id| {
                let marker = match self
                    .sweep_marker(id)
                    .and_then(|path| Ok((path.try_exists()?, path)))
                {
                    Ok((false, marker)) => marker,
                    Ok((true, _)) => return None,
                    Err(error) => return Some(Err(error)),
                };
                (!is_claimed(&snapshot, id)).then(|| Ok((id.clone(), marker)))
            })
            .collect()
    }

    fn sweep_marker(&self, id: &str) -> Result<PathBuf> {
        let hex = id
            .strip_prefix("sha256:")
            .filter(|hex| crate::image_build::build_key(hex))
            .ok_or_else(|| Error::Invalid(format!("noncanonical image ID {id}")))?;
        Ok(self
            .root
            .join(format!("image-sweep-pending-{}", hex.to_ascii_lowercase())))
    }

    pub(crate) fn reserve_sweep_batch<'a>(
        &self,
        markers: impl IntoIterator<Item = &'a Path>,
    ) -> Result<()> {
        for marker in markers {
            fs::File::create_new(marker)?.sync_all()?;
        }
        fs::File::open(&self.root)?.sync_all()?;
        Ok(())
    }

    fn remove_unclaimed(&self, id: &str, remove: impl FnOnce() -> Result<()>) -> Result<Removal> {
        if is_claimed(&self.load()?, id) {
            return Ok(Removal::Claimed);
        }
        remove()?;
        Ok(Removal::Removed)
    }
}

/// A prospective image deletion registered against combined-service queue intake.
/// Dropping it does not settle the deletion.
#[must_use]
pub struct QueuedImageReservation(PathBuf);

impl QueuedImageReservation {
    /// Release only once no engine delete was issued, or its terminal outcome is known.
    pub fn settle(self) -> Result<()> {
        Ok(fs::remove_file(self.0)?)
    }
}

fn queue_marker_has_content(entry: &fs::DirEntry) -> std::io::Result<bool> {
    match entry.metadata() {
        // The sweep can settle after read_dir returns the marker.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        result => result.map(|metadata| metadata.len() != 0),
    }
}

impl crate::Runner {
    /// Reserve an immutable candidate ID while the coordinator holds its intake guard.
    /// The caller must already have current queue proof. This does not authorize deletion.
    pub fn reserve_queued_image(&self, id: &str) -> Result<Option<QueuedImageReservation>> {
        let claims = self.image_claims();
        let lock = claims.open_lock()?;
        if lock.try_lock().is_err() {
            return Ok(None);
        }
        let marker = claims.sweep_marker(id)?;
        if marker.try_exists()? || is_claimed(&claims.load()?, id) {
            return Ok(None);
        }
        // Existing sweep markers are empty. Give only these new reservations queue authority,
        // and avoid scanning the attempt directory on legacy installations.
        fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join("queued-image-sweep-enabled"))?;
        let mut record = fs::File::create_new(&marker)?;
        record.write_all(b"queue\n")?;
        record.sync_all()?;
        fs::File::open(&self.root)?.sync_all()?;
        Ok(Some(QueuedImageReservation(marker)))
    }

    /// Check for outstanding prospective deletions under the coordinator's intake guard.
    /// A new opaque submission may refer to any outstanding ID.
    pub fn check_queued_image_intake(&self) -> Result<()> {
        if self.root.join("queued-image-sweep-enabled").try_exists()? {
            for entry in fs::read_dir(&self.root)? {
                let entry = entry?;
                if entry
                    .file_name()
                    .as_encoded_bytes()
                    .starts_with(b"image-sweep-pending-")
                    && queue_marker_has_content(&entry)?
                {
                    return Err(Error::Invalid(
                        "unsettled queued image sweep; retry after settlement".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    /// Check durable sweep reservations while the caller holds the image reload write guard.
    pub fn check_image_reload(&self) -> Result<()> {
        for entry in fs::read_dir(&self.root)? {
            let name = entry?.file_name();
            if name.as_encoded_bytes().starts_with(b"image-sweep-pending-") {
                return Err(Error::Invalid("cannot change configured images during an unsettled image deletion; confirm engine quiescence before clearing the sweep reservation".into()));
            }
        }
        Ok(())
    }

    /// Issue a claim for prepared Compose builds and the declared base service.
    pub fn claim_prepared_images(
        &self,
        id: &str,
        images: &mut crate::PreparedImages,
    ) -> Result<()> {
        crate::runner::valid_id(id)?;
        images.claim = if images.keys.is_empty() {
            None
        } else {
            Some(
                self.image_claims()
                    .ready(id, || self.inspect_prepared_claim(id, images))?,
            )
        };
        Ok(())
    }

    pub(crate) fn persist_prepared_start(
        &self,
        attempt: &crate::Attempt,
        images: Option<&crate::PreparedImages>,
        write_override: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let persist = || {
            write_override()?;
            self.save(attempt)
        };
        // Mixed-version callers can still start without a token until slice 2b-ii.
        let Some((images, token)) = images.zip(attempt.prepared_claim.as_ref()) else {
            return persist();
        };
        if !self.image_claims().begin_with(
            &attempt.id,
            token,
            || {
                let inspected = self.inspect_prepared_claim(&attempt.id, images)?;
                if inspected.is_empty() {
                    return Err(Error::Invalid(
                        "prepared image claim has no build keys".into(),
                    ));
                }
                Ok(inspected)
            },
            persist,
        )? {
            return Err(Error::StalePreparedClaim);
        }
        Ok(())
    }

    fn inspect_prepared_claim(
        &self,
        job: &str,
        images: &crate::PreparedImages,
    ) -> Result<BTreeMap<String, String>> {
        let builds: BTreeMap<_, _> = images
            .keys
            .iter()
            .map(|(service, key)| {
                let base = images.base.as_ref().filter(|base| &base.service == service);
                (key, base.map(|base| base.image.as_str()))
            })
            .collect();
        builds
            .into_iter()
            .map(|(key, base)| Ok((key.clone(), self.inspect_claim_image(job, key, base)?)))
            .collect()
    }

    fn inspect_claim_image(&self, job: &str, key: &str, base: Option<&str>) -> Result<String> {
        use crate::{docker, image_build};
        if !image_build::build_key(key) {
            return Err(Error::Invalid("invalid prepared image key".into()));
        }
        let tag = base.map_or_else(
            || image_build::shared_image(self.instance(), key),
            str::to_owned,
        );
        let output = match docker::preparation_text(
            job,
            &format!("docker image inspect {tag}"),
            &docker::words(&["image", "inspect", &tag]),
        ) {
            Err(Error::Docker(message)) if docker::image_not_found(&message) => {
                return Err(Error::StalePreparedClaim);
            }
            result => result?,
        };
        let records = docker::parse_image_inspection(&output)?;
        if let [image] = records.as_slice() {
            let labeled =
                |key: &str, value: &str| image.labels.get(key).is_some_and(|v| v == value);
            // A versioned base can be reused across runner instances. It retains its separate
            // retention policy; ordinary image teardown still checks the `job` component label.
            let owned = base.is_some()
                || (labeled("wrq.managed", "true")
                    && labeled("wrq.component", "job")
                    && labeled("wrq.image.runner", self.instance()));
            if owned
                && image.repo_tags.contains(&tag)
                && image
                    .id
                    .strip_prefix("sha256:")
                    .is_some_and(image_build::build_key)
            {
                return Ok(image.id.clone());
            }
        }
        Err(Error::Invalid(format!(
            "cannot claim unowned prepared image {tag}"
        )))
    }

    pub(crate) fn guard_tokenless_create(
        &self,
        attempt: &mut crate::Attempt,
        images: Option<&crate::PreparedImages>,
    ) -> Result<()> {
        let Some(images) = images.filter(|_| attempt.prepared_claim.is_none()) else {
            return Ok(());
        };
        let mut images = images.clone();
        self.claim_prepared_images(&attempt.id, &mut images)?;
        let Some(token) = images.claim.clone() else {
            return Ok(());
        };
        let mut guarded = attempt.clone();
        guarded.prepared_claim = Some(token.clone());
        if !self.image_claims().begin_with(
            &attempt.id,
            &token,
            || self.inspect_prepared_claim(&attempt.id, &images),
            || self.save(&guarded),
        )? {
            return Err(Error::StalePreparedClaim);
        }
        attempt.prepared_claim = Some(token);
        Ok(())
    }

    pub(crate) fn create_with_claim_evidence(
        &self,
        attempt: &mut crate::Attempt,
        no_build: bool,
        direct_lent: bool,
        logging: crate::job_logs::Logging,
    ) -> Result<bool> {
        let build = if no_build { "--no-build" } else { "--build" };
        self.job_logs.prepare(&attempt.id, logging)?;
        // Record uncertainty before Docker can act. A failed or interrupted client does not
        // prove that the daemon stopped creating containers.
        self.record_create_settlement(attempt, false)?;
        let single_create = self.fence_lent_launch(attempt, direct_lent, || {
            let mut action = vec!["create", build];
            if attempt.placement_preparation.is_some() {
                action.extend(["--pull", "never"]);
            }
            action.push(&attempt.service);
            self.compose_create(attempt, &action, logging)
        })?;
        self.record_create_settlement(attempt, true)?;
        Ok(single_create)
    }

    // A lost launch reply is not proof that Docker stopped acting. Keep the same durable
    // reservation for every launch that can put a container on the lent CPUs.
    pub(crate) fn fence_lent_launch<T>(
        &self,
        attempt: &crate::Attempt,
        direct_lent: bool,
        launch: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        if direct_lent {
            use std::io::Write;
            let mut marker = tempfile::NamedTempFile::new_in(&self.root)?;
            marker.write_all(crate::runner::boot_id()?.as_bytes())?;
            marker.as_file().sync_all()?;
            marker
                .persist_noclobber(self.lent_create_marker(&attempt.id))
                .map_err(|err| err.error)?;
            fs::File::open(&self.root)?.sync_all()?;
        }
        let result = launch()?;
        if direct_lent {
            fs::remove_file(self.lent_create_marker(&attempt.id))?;
            fs::File::open(&self.root)?.sync_all()?;
        }
        Ok(result)
    }

    fn lent_create_marker(&self, id: &str) -> PathBuf {
        self.root.join(format!("lent-create-{id}"))
    }

    fn lent_cleanup_proof(&self, id: &str) -> PathBuf {
        self.root.join(format!("lent-cleaned-{id}"))
    }

    /// Whether boot-change cleanup settled the create without an attempt record.
    pub fn lent_create_cleaned(&self, id: &str) -> Result<bool> {
        crate::runner::valid_id(id)?;
        let cleaned = self.lent_cleanup_proof(id).try_exists()?;
        if cleaned {
            fs::File::open(&self.root)?.sync_all()?;
        }
        Ok(cleaned)
    }

    /// Whether a direct lent Compose create may still be in flight on the daemon.
    pub fn lent_create_pending(&self, id: &str) -> Result<bool> {
        crate::runner::valid_id(id)?;
        Ok(self.lent_create_marker(id).try_exists()?)
    }

    /// Settle a failed direct create only after a different host boot and fresh owned cleanup.
    pub fn settle_lent_create(
        &self,
        id: &str,
        attempt: Option<&mut crate::Attempt>,
    ) -> Result<bool> {
        crate::runner::valid_id(id)?;
        let marker = self.lent_create_marker(id);
        let boot = fs::read_to_string(&marker)?;
        if boot.is_empty()
            || boot == crate::runner::boot_id()?
            || attempt
                .as_ref()
                .is_some_and(|attempt| attempt.phase != crate::Phase::Ended)
        {
            return Ok(false);
        }
        if let Some(attempt) = attempt {
            attempt.cleaned = false;
            attempt.prepared_create_settled = true;
            self.cleanup(attempt)?;
            fs::remove_file(marker)?;
        } else {
            // Only the owned containers bear CPUs; without attempt metadata leave other resources
            // and prepared image claims to their conservative recovery policies.
            for container in self.resources(id)? {
                crate::docker::remove("container", &container)?;
            }
            // No attempt snapshot can carry the result. Keep it replayable across a lost reply.
            fs::rename(marker, self.lent_cleanup_proof(id))?;
        }
        fs::File::open(&self.root)?.sync_all()?;
        Ok(true)
    }

    fn record_create_settlement(&self, attempt: &mut crate::Attempt, settled: bool) -> Result<()> {
        if attempt.prepared_claim.is_some() || attempt.placement_preparation.is_some() {
            attempt.prepared_create_settled = settled;
            self.save(attempt)?;
        }
        Ok(())
    }

    pub(crate) fn release_prepared_claim(&self, attempt: &crate::Attempt) -> Result<()> {
        if let Some(token) = &attempt.prepared_claim {
            if attempt.prepared_create_settled {
                let claims = self.image_claims();
                let snapshot = claims.snapshot()?;
                if let Some(claim) = snapshot
                    .claims
                    .get(&attempt.id)
                    .filter(|claim| claim.token == *token && claim.phase == ClaimPhase::Starting)
                {
                    // Queue before releasing: another cleanup must not lose the latest grace.
                    self.queue_teardown_images(claim.images.values().cloned());
                }
                claims.release(&attempt.id, token, ClaimPhase::Starting)?;
            } else {
                eprintln!(
                    "wrq: keeping prepared image claim for {}: Compose create settlement unknown",
                    attempt.id
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/image_claims_tests.rs"]
mod tests;
