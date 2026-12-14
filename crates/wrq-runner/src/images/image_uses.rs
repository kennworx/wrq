//! Durable observations of local image use. These rows do not authorize deletion on their own.
use std::{collections::BTreeSet, path::Path, time::Duration};

use rusqlite::{params, Connection};

use crate::{compose_config::Config, docker, runner::Result, PreparedImages, Runner};

/// Compose inputs that can be inspected without launching or claiming a project.
#[derive(Clone, Copy)]
pub enum ImageUseSource<'a> {
    /// An uploaded declaration, any selected images, and whether Compose will build.
    Compose(&'a wrq_core::ContainerJob, Option<&'a PreparedImages>, bool),
    /// The runner-generated model Compose declaration, with literal image references.
    Model(&'a str),
}

impl Runner {
    /// Sample an attempt's local base references before acquiring the admission guard.
    pub fn observe_attempt_images(
        &self,
        job: &str,
        attempt: &str,
        project: &str,
        tree: &Path,
        source: ImageUseSource<'_>,
    ) {
        let Ok(tree) = tree.canonicalize() else {
            return;
        };
        let references = match source {
            ImageUseSource::Compose(declared, prepared, builds) => self
                .image_use_config(&tree, attempt, declared, prepared, false)
                .map(|config| config.base_references(&tree, builds, prepared)),
            ImageUseSource::Model(compose) => serde_norway::from_str::<Config>(compose)
                .ok()
                .map(|config| config.base_references(&tree, false, None)),
        };
        if let Some(references) = references {
            UseSite {
                root: &self.root,
                project,
                job,
                scope: Scope::Attempt(attempt),
            }
            .bases(references);
        }
    }

    /// Resolve authoritative local IDs for a queued declaration. Missing images, unsupported
    /// references and failed inspection all mean unknown, not an empty set. Run off admission.
    pub fn queued_image_ids(
        &self,
        tree: &Path,
        attempt: &str,
        job: &wrq_core::ContainerJob,
    ) -> Option<BTreeSet<String>> {
        let tree = tree.canonicalize().ok()?;
        let mut references = self
            .image_use_config(&tree, attempt, job, None, true)?
            .queued_references(&tree, job.image.as_ref().map(|_| job.service.as_str()))?;
        if let Some(base) = &job.image {
            references.extend(queued_recipe_references(
                &recipe(&tree, &tree.join(&base.dockerfile))?,
                &[],
            )?);
            references.insert(
                crate::BuildInputs::declared(&tree, job)
                    .ok()??
                    .image(self.instance()),
            );
        }
        docker::with_read_deadline(Duration::from_secs(2), || {
            references
                .into_iter()
                .map(|reference| {
                    if !image_reference(&reference) {
                        return None;
                    }
                    let mut images = docker::inspect_images(&[reference]).ok()?;
                    let image = (images.len() == 1).then(|| images.pop()).flatten()?;
                    image
                        .id
                        .strip_prefix("sha256:")
                        .is_some_and(crate::image_build::build_key)
                        .then_some(image.id)
                })
                .collect()
        })
    }

    fn image_use_config(
        &self,
        tree: &Path,
        attempt: &str,
        job: &wrq_core::ContainerJob,
        prepared: Option<&PreparedImages>,
        require_literal: bool,
    ) -> Option<Config> {
        crate::runner::valid_id(attempt).ok()?;
        let compose = wrq_core::Compose::load(tree, &job.compose, &|file| {
            // A retry can change WRQ_JOB_ID and the Compose project. Do not claim
            // completeness for interpolation that we cannot prove independent of the attempt.
            recipe(tree, file)
                .filter(|text| !require_literal || !text.contains('$'))
                .ok_or(std::io::ErrorKind::InvalidInput.into())
        })
        .ok()?;
        let services = compose.started_by(&job.service).ok()?;
        // The default project name is advisory here; never reserve it from the preflight.
        let name =
            match prepared.filter(|images| !images.keys.is_empty() && !images.project.is_empty()) {
                Some(images) => images.project.clone(),
                None => self.project_name_with(attempt, |_| Ok(false)).ok()?,
            };
        let env = job.env.for_job(attempt);
        env.validate_process().ok()?;
        let mut compose_args = vec![
            "compose".to_owned(),
            "--project-name".to_owned(),
            name,
            "--file".to_owned(),
            tree.join(&job.compose).to_string_lossy().into_owned(),
            "config".to_owned(),
            "--format".to_owned(),
            "json".to_owned(),
        ];
        compose_args.extend(services.iter().cloned());
        let engine = crate::engine::container_engine::active_engine()?;
        let envs: Vec<(String, String)> = env
            .values()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let output = engine
            .compose(&compose_args, &envs, Duration::from_secs(2))
            .ok()?;
        output
            .status
            .success()
            .then(|| serde_json::from_slice::<Config>(&output.stdout).ok())
            .flatten()
            .filter(|config| !require_literal || config.covers_services(&services))
    }
}

#[cfg(test)]
#[path = "tests/image_uses_tests.rs"]
mod tests;

#[derive(Clone, Copy)]
enum Role {
    Base,
    Built,
}

pub(crate) enum Scope<'a> {
    Attempt(&'a str),
    Build { key: &'a str, generation: u64 },
}

pub(crate) struct UseSite<'a> {
    pub(crate) root: &'a Path,
    pub(crate) project: &'a str,
    pub(crate) job: &'a str,
    pub(crate) scope: Scope<'a>,
}

impl UseSite<'_> {
    pub(crate) fn bases(&self, references: BTreeSet<String>) {
        let result = docker::with_read_deadline(Duration::from_secs(2), || {
            let mut rows = Vec::new();
            for tag in references.into_iter().filter(|tag| image_reference(tag)) {
                if let Some(image) = docker::inspect_images(std::slice::from_ref(&tag))?.pop() {
                    rows.push((image.id, tag));
                }
            }
            self.record(Role::Base, rows)
        });
        self.warn(result);
    }

    pub(crate) fn built(&self, images: Vec<(String, String)>) {
        self.warn(self.record(Role::Built, images));
    }

    fn warn(&self, result: Result<()>) {
        if let Err(error) = result {
            eprintln!("wrq: could not record image uses for {}: {error}", self.job);
        }
    }

    fn record(&self, role: Role, mut images: Vec<(String, String)>) -> Result<()> {
        images.retain(|(id, _)| {
            id.strip_prefix("sha256:")
                .is_some_and(crate::image_build::build_key)
        });
        if images.is_empty() {
            return Ok(());
        }
        let role = match role {
            Role::Base => "base",
            Role::Built => "built",
        };
        let now = i64::try_from(crate::runner::now()).unwrap_or(i64::MAX);
        let (attempt, key, generation) = match self.scope {
            Scope::Attempt(id) => (Some(id), None, None),
            Scope::Build { key, generation } => (None, Some(key), Some(generation.to_string())),
        };
        let mut db = Connection::open(self.root.join("image-uses.sqlite"))?;
        db.busy_timeout(Duration::from_millis(100))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS image_uses (
            image_id TEXT NOT NULL,
            tag TEXT NOT NULL,
            project TEXT NOT NULL,
            job TEXT NOT NULL,
            attempt TEXT,
            build_key TEXT,
            build_generation TEXT,
            role TEXT NOT NULL CHECK (role IN ('base', 'built')),
            first_ms INTEGER NOT NULL,
            last_ms INTEGER NOT NULL,
            CHECK ((attempt IS NOT NULL AND build_key IS NULL AND build_generation IS NULL)
                OR (attempt IS NULL AND build_key IS NOT NULL AND build_generation IS NOT NULL))
        ) STRICT;
        CREATE UNIQUE INDEX IF NOT EXISTS image_use_identity ON image_uses
          (image_id, tag, project, job, role, coalesce(attempt, ''), coalesce(build_key, ''), coalesce(build_generation, ''))",
        )?;
        let tx = db.transaction()?;
        {
            let mut insert = tx.prepare(
                "INSERT INTO image_uses VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)
                ON CONFLICT DO UPDATE SET first_ms = min(first_ms, excluded.first_ms),
                                          last_ms = max(last_ms, excluded.last_ms)",
            )?;
            for (id, tag) in images {
                insert.execute(params![
                    id,
                    tag,
                    self.project,
                    self.job,
                    attempt,
                    key,
                    generation,
                    role,
                    now
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

pub(crate) fn queued_recipe_references(
    recipe: &str,
    options: &[String],
) -> Option<BTreeSet<String>> {
    // Do not prove a negative for custom frontends or syntax that can name extra images.
    if recipe.lines().any(|line| {
        line.to_ascii_lowercase()
            .replace([' ', '\t'], "")
            .starts_with("#syntax=")
    }) {
        return None;
    }
    crate::dockerfile_sources::instructions(recipe, |_, instruction| {
        // A flag can span physical lines, so inspect only after joining continuations.
        if ["--from", "--platform", "--mount", "<<"]
            .iter()
            .any(|token| instruction.contains(token))
        {
            return Err("unsupported Dockerfile image source".into());
        }
        Ok(())
    })
    .ok()?;
    let (bases, complete) = crate::job_image::resolve_bases(recipe, options);
    complete.then(|| bases.into_values().collect())
}

fn image_reference(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.:/@".contains(&byte))
}

/// A Compose build can point outside the uploaded tree; provenance must not read such a file.
pub(crate) fn recipe(tree: &Path, dockerfile: &Path) -> Option<String> {
    let path = dockerfile.canonicalize().ok()?;
    if !path.starts_with(tree) || !std::fs::metadata(&path).ok()?.is_file() {
        return None;
    }
    std::fs::read_to_string(path).ok()
}
