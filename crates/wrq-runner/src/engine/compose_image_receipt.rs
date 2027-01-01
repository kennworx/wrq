//! Exact Compose image use, distinct from advisory tag observations.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::Duration,
};

use crate::{
    docker, runner::Result, snapshot_db, Attempt, ImageUseCoverage, ImageUseScope, Runner,
};
use wrq_core::UnixMillis;

const ROSTER: &str = "compose-image-roster.sqlite";
const LOOKUP_BOUND: Duration = Duration::from_secs(2);

struct ServiceImage {
    service: String,
    image: String,
}

type Roster = BTreeMap<String, ServiceImage>; // keyed by container ID
pub(crate) type UseScope<'a> = (&'a ImageUseCoverage, ImageUseScope);

struct CreateReceipt {
    used_ms: UnixMillis,
    roster: Roster,
}

impl CreateReceipt {
    fn save(&self, dir: &Path) -> Result<()> {
        snapshot_db::publish_noclobber(&dir.join(ROSTER), |db| {
            db.execute_batch(
                "CREATE TABLE compose_create (
                    singleton INTEGER PRIMARY KEY CHECK(singleton=1), used_ms INTEGER NOT NULL
                 ) STRICT;
                 CREATE TABLE compose_roster (
                    container_id TEXT PRIMARY KEY, service TEXT NOT NULL UNIQUE, image_id TEXT NOT NULL
                 ) STRICT;",
            )?;
            db.execute(
                "INSERT INTO compose_create VALUES(1,?1)",
                [self.used_ms.as_millis().cast_signed()],
            )?;
            let mut insert = db.prepare("INSERT INTO compose_roster VALUES(?1,?2,?3)")?;
            for (id, entry) in &self.roster {
                insert.execute(rusqlite::params![id, entry.service, entry.image])?;
            }
            Ok(())
        })?;
        Ok(())
    }

    fn load(dir: &Path) -> Result<Self> {
        let db = snapshot_db::open(&dir.join(ROSTER))?;
        let used_ms = db.query_row(
            "SELECT used_ms FROM compose_create WHERE singleton=1",
            [],
            |row| {
                Ok(UnixMillis::from_millis(
                    row.get::<_, i64>(0)?.cast_unsigned(),
                ))
            },
        )?;
        let mut stmt = db.prepare("SELECT container_id, service, image_id FROM compose_roster")?;
        let roster = stmt
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    ServiceImage {
                        service: row.get(1)?,
                        image: row.get(2)?,
                    },
                ))
            })?
            .collect::<rusqlite::Result<Roster>>()?;
        Ok(Self { used_ms, roster })
    }
}

impl Runner {
    pub(crate) fn begin_compose_image_use(&self) -> Result<Option<UseScope<'_>>> {
        self.image_use_coverage()
            .map(|journal| Ok((journal, journal.begin_operation()?)))
            .transpose()
    }

    pub(crate) fn capture_create_image_use(
        &self,
        (journal, scope): UseScope<'_>,
        attempt: &Attempt,
        expected: &BTreeSet<String>,
        containers: &[docker::Container],
        used_ms: UnixMillis,
    ) {
        let receipt = create_roster(expected, containers, used_ms)
            .filter(|receipt| project_matches(attempt, &receipt.roster));
        let Some(receipt) = receipt else { return };
        let result = (|| {
            receipt.save(&self.directory(&attempt.id))?;
            journal.record_compose(
                scope,
                receipt.roster.values().map(|entry| entry.image.as_str()),
                receipt.used_ms.as_millis(),
            )
        })();
        warn(attempt, result);
    }

    // Reload the durable create evidence even for an immediate launch; a saved roster alone
    // cannot show which containers the engine can still select or whether they have started.
    pub(crate) fn prepare_launch_image_use(&self, attempt: &Attempt) -> Option<LaunchEvidence> {
        let receipt = CreateReceipt::load(&self.directory(&attempt.id)).ok()?;
        let saved_ids: BTreeSet<_> = attempt
            .container_identities
            .as_ref()?
            .iter()
            .map(|identity| &identity.id)
            .collect();
        if !saved_ids.into_iter().eq(receipt.roster.keys()) {
            return None;
        }
        let containers = self.launch_containers(attempt, &receipt)?;
        containers
            .iter()
            .all(|c| c.state.status == "created")
            .then_some(LaunchEvidence(receipt))
    }

    pub(crate) fn capture_launch_image_use(
        &self,
        (journal, scope): UseScope<'_>,
        attempt: &Attempt,
        LaunchEvidence(receipt): LaunchEvidence,
        begin: UnixMillis,
        end: UnixMillis,
    ) {
        let Some(containers) = self.launch_containers(attempt, &receipt) else {
            return;
        };
        // A sidecar can already have exited by the inspect. Its engine start time, not
        // Running, distinguishes a completed start from a success reply that missed it.
        let times: Option<Vec<_>> = containers
            .iter()
            .map(|container| {
                let started =
                    chrono::DateTime::parse_from_rfc3339(&container.state.started_at).ok()?;
                let at = UnixMillis::from_millis(u64::try_from(started.timestamp_millis()).ok()?);
                (begin..=end)
                    .contains(&at)
                    .then_some((container.image.as_str(), at.as_millis()))
            })
            .collect();
        if let Some(times) = times {
            warn(
                attempt,
                journal.record_compose_times(scope, times.into_iter()),
            );
        }
    }

    fn launch_containers(
        &self,
        attempt: &Attempt,
        receipt: &CreateReceipt,
    ) -> Option<Vec<docker::Container>> {
        if receipt.roster.is_empty() || !project_matches(attempt, &receipt.roster) {
            return None;
        }
        let mut args = docker::words(&["inspect"]);
        args.extend(receipt.roster.keys().cloned());
        let reply = docker::text_within(LOOKUP_BOUND, &args).ok()?;
        let containers: Vec<docker::Container> = serde_json::from_str(&reply).ok()?;
        if containers.len() != receipt.roster.len() {
            return None;
        }
        let mut seen = BTreeSet::new();
        for container in &containers {
            let entry = receipt.roster.get(&container.id)?;
            let labels = &container.config.labels;
            if !seen.insert(&container.id)
                || entry.image != container.image
                || entry.service != container_service(container)?
                || ![
                    ("wrq.runner", self.instance()),
                    ("wrq.host", self.config().host.as_str()),
                    ("wrq.job", attempt.id.as_str()),
                    ("com.docker.compose.project", attempt.project_name.as_str()),
                ]
                .into_iter()
                .all(|(key, value)| labels.get(key).is_some_and(|label| label == value))
            {
                return None;
            }
        }
        Some(containers)
    }
}

pub(crate) struct LaunchEvidence(CreateReceipt);

fn create_roster(
    expected: &BTreeSet<String>,
    containers: &[docker::Container],
    used_ms: UnixMillis,
) -> Option<CreateReceipt> {
    let mut missing = expected.clone();
    let mut roster = Roster::new();
    for container in containers {
        let service = missing.take(container_service(container)?)?;
        let entry = ServiceImage {
            service,
            image: container.image.clone(),
        };
        if roster.insert(container.id.clone(), entry).is_some() {
            return None;
        }
    }
    (!roster.is_empty() && missing.is_empty()).then_some(CreateReceipt { used_ms, roster })
}

fn container_service(container: &docker::Container) -> Option<&str> {
    let labels = &container.config.labels;
    if labels
        .get("com.docker.compose.oneoff")
        .is_some_and(|value| !value.eq_ignore_ascii_case("false"))
        || !immutable_image(&container.image)
    {
        return None;
    }
    labels.get("com.docker.compose.service").map(String::as_str)
}

fn immutable_image(image: &str) -> bool {
    image
        .strip_prefix("sha256:")
        .is_some_and(crate::image_build::build_key)
}

fn project_matches(attempt: &Attempt, roster: &Roster) -> bool {
    // The owned inspection is filtered by wrq labels. Also check the project-wide list:
    // a container Compose can select that is missing those labels must veto the receipt.
    let filter = format!("label=com.docker.compose.project={}", attempt.project_name);
    let args = docker::words(&["ps", "-a", "-q", "--no-trunc", "--filter", &filter]);
    docker::text_within(LOOKUP_BOUND, &args).is_ok_and(|ids| {
        let mut ids: Vec<_> = ids.lines().collect();
        ids.sort_unstable();
        ids.into_iter().eq(roster.keys().map(String::as_str))
    })
}

fn warn(attempt: &Attempt, result: Result<()>) {
    if let Err(error) = result {
        eprintln!(
            "wrq: attempt {}: could not record exact Compose image use: {error}",
            attempt.id
        );
    }
}
