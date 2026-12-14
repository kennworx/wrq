//! The resolved Compose model used before creating any job resources.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;

use crate::runner::{Error, Result, Runner};

#[derive(Deserialize)]
pub(crate) struct Config {
    services: BTreeMap<String, Service>,
    #[serde(default)]
    models: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub(crate) volumes: BTreeMap<String, Volume>,
}

#[derive(Deserialize)]
struct Service {
    #[serde(default)]
    volumes: Vec<Mount>,
    entrypoint: Option<serde_json::Value>,
    command: Option<serde_json::Value>,
    build: Option<serde_json::Value>,
    image: Option<String>,
    pull_policy: Option<String>,
    platform: Option<String>,
    provider: Option<serde_json::Value>,
    scale: Option<serde_json::Value>,
    deploy: Option<serde_json::Value>,
    #[serde(flatten)]
    extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Mount {
    #[serde(rename = "bind")]
    Bind { source: PathBuf },
    #[serde(rename = "image")]
    Image,
    #[serde(rename = "volume")]
    Volume,
    #[serde(rename = "tmpfs")]
    Tmpfs,
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
pub(crate) struct Volume {
    pub(crate) name: Option<String>,
    driver: Option<serde_json::Value>,
    driver_opts: Option<serde_json::Value>,
    external: Option<serde_json::Value>,
}

fn build_recipe(tree: &Path, build: &serde_json::Value) -> Option<String> {
    build["dockerfile_inline"].as_str().map_or_else(
        || {
            let context = Path::new(build["context"].as_str()?);
            let dockerfile = build["dockerfile"].as_str().unwrap_or("Dockerfile");
            crate::image_uses::recipe(tree, &context.join(dockerfile))
        },
        |inline| Some(inline.to_owned()),
    )
}

fn dockerfile_bases(tree: &Path, build: &serde_json::Value) -> BTreeSet<String> {
    let options: Vec<_> = build["args"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(name, value)| Some(format!("--build-arg={name}={}", value.as_str()?)))
        .collect();
    build_recipe(tree, build).map_or_else(BTreeSet::new, |recipe| {
        crate::job_image::bases(&recipe, &options)
            .into_values()
            .collect()
    })
}

fn queued_build_references(tree: &Path, build: &serde_json::Value) -> Option<BTreeSet<String>> {
    // Additional build contexts can supply image references of their own.
    if ["additional_contexts", "platforms"]
        .iter()
        .any(|key| !build[key].is_null())
    {
        return None;
    }
    let options = build["args"]
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, value)| Some(format!("--build-arg={name}={}", value.as_str()?)))
        .collect::<Option<Vec<_>>>()?;
    crate::image_uses::queued_recipe_references(&build_recipe(tree, build)?, &options)
}

impl Service {
    fn ordinary_image(&self) -> bool {
        self.build.is_none()
            && self.image.as_ref().is_some_and(|image| !image.is_empty())
            && self.provider.is_none()
            && self.platform.is_none()
            && self
                .scale
                .as_ref()
                .is_none_or(|scale| scale.as_u64() == Some(1))
            && self.deploy.as_ref().is_none_or(|deploy| {
                deploy
                    .get("replicas")
                    .is_none_or(|replicas| replicas.as_u64() == Some(1))
            })
            && self
                .volumes
                .iter()
                .all(|mount| matches!(mount, Mount::Volume | Mount::Tmpfs))
            && [
                "use_api_socket",
                "privileged",
                "devices",
                "volumes_from",
                "runtime",
                "post_start",
                "pre_stop",
            ]
            .iter()
            .all(|key| !self.extra.contains_key(*key))
    }
}

impl Config {
    pub(crate) fn exact_image_roster(&self, started: &BTreeSet<String>) -> bool {
        !started.is_empty()
            && self.models.is_empty()
            && self.services.keys().eq(started)
            && self.services.values().all(Service::ordinary_image)
            && self.volumes.values().all(|volume| {
                volume
                    .driver
                    .as_ref()
                    .is_none_or(|driver| driver == "local")
                    && volume.driver_opts.is_none()
                    && volume
                        .external
                        .as_ref()
                        .is_none_or(|external| external == false)
            })
    }

    pub(crate) fn covers_services(&self, started: &BTreeSet<String>) -> bool {
        started.iter().all(|name| self.services.contains_key(name))
    }

    pub(crate) fn queued_references(
        &self,
        tree: &Path,
        declared_main: Option<&str>,
    ) -> Option<BTreeSet<String>> {
        if !self.models.is_empty() || self.services.is_empty() {
            return None;
        }
        let mut references = BTreeSet::new();
        for (name, service) in &self.services {
            if service.platform.is_some()
                || service.provider.is_some()
                || service
                    .volumes
                    .iter()
                    .any(|mount| matches!(mount, Mount::Image))
            {
                return None;
            }
            if declared_main == Some(name) {
                continue;
            }
            if let Some(build) = &service.build {
                references.extend(queued_build_references(tree, build)?);
            } else if service.image.is_none() {
                return None;
            }
            references.extend(service.image.clone());
        }
        Some(references)
    }

    pub(crate) fn base_references(
        &self,
        tree: &Path,
        builds: bool,
        prepared: Option<&crate::PreparedImages>,
    ) -> BTreeSet<String> {
        let mut references = BTreeSet::new();
        for (name, service) in &self.services {
            // A prepared run image is output, not a base. For a declared base, use the
            // selected version rather than the image the override will replace.
            if let Some(images) = prepared.filter(|images| images.keys.contains_key(name)) {
                references.extend(
                    images
                        .base
                        .as_ref()
                        .filter(|base| &base.service == name)
                        .map(|base| base.image.clone()),
                );
                continue;
            }
            if builds {
                if let Some(build) = &service.build {
                    references.extend(dockerfile_bases(tree, build));
                    continue;
                }
            }
            references.extend(service.image.clone());
        }
        references
    }

    pub(crate) fn check_no_builds(&self) -> Result<()> {
        if self
            .services
            .values()
            .any(|service| service.build.is_some())
        {
            return Err(Error::Invalid(
                "leased starts do not support Compose builds".into(),
            ));
        }
        Ok(())
    }

    /// Check cold images before Compose create can leave indeterminate resources behind.
    /// Refresh policies and platform selection stay on the legacy path.
    pub(crate) fn cold_pull_services(&self, job: &str) -> Result<Vec<&str>> {
        // Model downloads do not use the image pull policy; a provider delegates creation.
        if !self.models.is_empty()
            || self
                .services
                .values()
                .any(|service| service.provider.is_some())
        {
            return Err(Error::Invalid(
                "placement preparation does not support Compose models or providers".into(),
            ));
        }
        // Compose can pull image-mount sources even when create uses --pull never.
        if self.services.values().any(|service| {
            service
                .volumes
                .iter()
                .any(|mount| matches!(mount, Mount::Image))
        }) {
            return Err(Error::Invalid(
                "placement preparation does not support image-backed mounts".into(),
            ));
        }
        let mut cold = Vec::new();
        for (name, service, image) in self.services.iter().filter_map(|(name, service)| {
            service.image.as_deref().map(|image| (name, service, image))
        }) {
            if service.platform.is_some()
                || !Runner::placement_preflight_policy(service.pull_policy.as_deref())
            {
                return Err(Error::Invalid(format!(
                    "service {name}: placement preparation does not support image refresh or platform selection"
                )));
            }
            if !crate::BuildInputs::inspect_image(image, Some(job))? {
                if service.pull_policy.as_deref() == Some("never") {
                    return Err(Error::Invalid(format!(
                        "service {name}: local image missing and pull_policy is never"
                    )));
                }
                cold.push(name.as_str());
            }
        }
        Ok(cold)
    }

    pub(crate) fn check_tools_entry(&self, name: &str) -> Result<()> {
        let wrapper = crate::foreign_tools::WRAPPER;
        if self.services.get(name).is_some_and(|service| {
            use serde_json::Value::Array;
            matches!(&service.entrypoint, Some(Array(entry)) if entry.len() == 1 && entry[0] == wrapper)
                && matches!(&service.command, Some(Array(command)) if !command.is_empty())
        }) {
            return Ok(());
        }
        Err(Error::Invalid(format!(
            "service `{name}` with foreign-image tools requires entrypoint: [{wrapper}] and a nonempty command list"
        )))
    }

    pub(crate) fn check_mounts(&self, tree: &Path, started: &BTreeSet<String>) -> Result<()> {
        for name in started {
            let service = self.services.get(name).ok_or_else(|| {
                Error::Invalid(format!("resolved compose config has no service `{name}`"))
            })?;
            for mount in &service.volumes {
                if let Mount::Bind { source } = mount {
                    if !source.is_absolute() {
                        return Err(Error::Invalid(format!(
                            "service `{name}` has a bind source that Compose did not resolve to an absolute path"
                        )));
                    }
                    let mut path = PathBuf::new();
                    for component in source.components() {
                        if component == Component::ParentDir {
                            path.pop();
                        } else {
                            path.push(component);
                        }
                    }
                    if path.starts_with(tree) {
                        return Err(wrq_core::OverrideError::TreeBindMount {
                            service: name.clone(),
                            path,
                        }
                        .into());
                    }
                }
            }
        }
        Ok(())
    }
}
