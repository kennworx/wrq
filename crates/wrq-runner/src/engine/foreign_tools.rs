//! Exact-image prerequisite check and runner scripts for declared foreign images.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use serde_norway::{Mapping, Value};

use crate::runner::Result;
use crate::{docker, Attempt, Error, RunRequest, Runner};

const PROBE: &str = r#"
root=${1-}
if [ -x "$root/usr/local/bin/wrq-tools-exec" ] && [ -x "$root/usr/local/bin/wrq-tools-install" ] && [ -r "$root/usr/local/bin/wrq-tools-env" ]; then
    echo bundled
    exit
fi
for tool in bash sh jq flock curl mise awk grep find; do
    command -v "$tool" >/dev/null || { echo "missing $tool"; exit; }
done
[ -x "$root/usr/bin/env" ] || { echo 'missing /usr/bin/env'; exit; }
for tool in cat chmod cp cut date dirname du head ln mkdir mktemp mv readlink realpath rm rmdir sha256sum sleep sort stat tail tee tr; do
    command -v "$tool" >/dev/null || { echo "missing coreutils ($tool)"; exit; }
done
realpath -m -- / >/dev/null 2>&1 || { echo 'missing coreutils (realpath -m)'; exit; }
du -sb --exclude=.install.lock /dev/null >/dev/null 2>&1 || { echo 'missing coreutils (du -sb --exclude)'; exit; }
echo foreign
"#;

pub(crate) const WRAPPER: &str = "/opt/wrq/bin/wrq-tools-exec";
const SCRIPTS: [(&str, &[u8], u32); 3] = [
    (
        "wrq-tools-install",
        include_bytes!("../../../../docker/job-image/wrq-tools-install"),
        0o755,
    ),
    (
        "wrq-tools-exec",
        include_bytes!("../../../../docker/job-image/wrq-tools-exec"),
        0o755,
    ),
    (
        "wrq-tools-env",
        include_bytes!("../../../../docker/job-image/wrq-tools-env"),
        0o644,
    ),
];

pub(crate) const SCRIPTS_TARGET: &str = "/opt/wrq/bin";

pub(crate) fn write_tools_scripts(dir: &Path) -> Result<()> {
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755))?;
    for (name, contents, mode) in SCRIPTS {
        let path = dir.join(name);
        fs::write(&path, contents)?;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

impl Runner {
    // The exact checked ID also goes into Compose, so a changed tag cannot substitute an
    // unchecked image. The embedded scripts come from this executable's source version.
    pub(crate) fn prepare_declared_tools(
        &self,
        attempt: &Attempt,
        request: &RunRequest<'_>,
        images: Option<&crate::PreparedImages>,
        doc: &mut Value,
    ) -> Result<bool> {
        let base = images
            .and_then(|images| images.base.as_ref())
            .ok_or_else(|| {
                Error::Invalid("tools on a declared image require a prepared base image".into())
            })?;
        let result = docker::preparation_text(
            &attempt.id,
            "docker image inspect",
            &docker::words(&["image", "inspect", "--format", "{{.Id}}", &base.image]),
        )?;
        let image = result.trim();
        let cpus = request
            .tests_pool
            .map_or(request.cpu_ids, |share| share.ids.as_slice());
        let bundled = self.check_tools_image(attempt, image, cpus)?;
        let service = &mut doc["services"][&attempt.service];
        service["image"] = image.into();
        if !bundled {
            let dir = self.directory(&attempt.id).join("tools-bin");
            let source = crate::container_api_proxy::engine_bind_source(&dir)?;
            fs::create_dir(&dir)?;
            write_tools_scripts(&dir)?;
            let mount = Mapping::from_iter([
                ("type".into(), "bind".into()),
                (
                    "source".into(),
                    source.to_string_lossy().replace('$', "$$").into(),
                ),
                ("target".into(), SCRIPTS_TARGET.into()),
                ("read_only".into(), true.into()),
                (
                    "bind".into(),
                    Mapping::from_iter([("create_host_path".into(), false.into())]).into(),
                ),
            ]);
            let mut volumes = service["volumes"]
                .as_sequence()
                .cloned()
                .unwrap_or_default();
            volumes.push(mount.into());
            service["volumes"] = volumes.into();
        }
        fs::write(
            self.directory(&attempt.id).join("override.yml"),
            serde_norway::to_string(doc)?,
        )?;
        Ok(!bundled)
    }

    /// Check an exact `sha256:` image ID on an attempt's admitted CPUs. Returns whether the
    /// image already bundles the scripts. The caller must serialize this with attempt operations
    /// and keep the reservation while [`Runner::lent_create_pending`] reports uncertainty,
    /// even if the probe failed and no container is currently visible.
    pub fn check_tools_image(
        &self,
        attempt: &Attempt,
        image: &str,
        cpu_ids: &[u32],
    ) -> Result<bool> {
        if !image
            .strip_prefix("sha256:")
            .is_some_and(crate::image_build::build_key)
        {
            return Err(Error::Invalid(
                "tools prerequisite check requires an exact image ID".into(),
            ));
        }
        crate::runner::valid_id(&attempt.id)?;
        if cpu_ids.is_empty() {
            return Err(Error::Invalid(
                "tools prerequisite check requires admitted CPU IDs".into(),
            ));
        }
        let cpuset = cpu_ids
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let memory = attempt.memory_limit.to_string();
        let labels = [
            format!("wrq.job={}", attempt.id),
            format!("wrq.host={}", attempt.host),
            format!("wrq.runner={}", self.instance()),
            format!("wrq.created={}", crate::runner::now()),
        ];
        let args = docker::words(&[
            "create",
            "--pull=never",
            "--network=none",
            "--read-only",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--pids-limit=32",
            "--cpuset-cpus",
            &cpuset,
            "--cpus=1",
            "--workdir=/",
            "--memory",
            &memory,
            "--label",
            "wrq.managed=true",
            "--label",
            "wrq.component=job",
            "--label",
            &labels[0],
            "--label",
            &labels[1],
            "--label",
            &labels[2],
            "--label",
            &labels[3],
            "--entrypoint",
            "/bin/sh",
            image,
            "-c",
            PROBE,
        ]);
        // A delayed create cannot run: only the returned immutable container ID can be started.
        let container = docker::text(&args)?;
        let container = container.trim();
        if !crate::image_build::build_key(container) {
            return Err(Error::Invalid(
                "prerequisite probe returned no exact container ID".into(),
            ));
        }
        let output = self
            .fence_lent_launch(attempt, true, || {
                let result = self
                    .check_start_confirmation(&attempt.id)
                    .and_then(|()| docker::text(&docker::words(&["start", "--attach", container])));
                // Only a confirmed removal makes even a delayed start of this ID impossible.
                docker::command(&docker::words(&["rm", "--force", "--volumes", container]))?;
                Ok(result)
            })?
            .map_err(|error| {
                Error::Docker(format!(
                    "prerequisite shell /bin/sh in image `{image}` failed: {error}"
                ))
            })?;
        match output.trim() {
            "bundled" => Ok(true),
            "foreign" => Ok(false),
            missing if missing.starts_with("missing ") => {
                Err(Error::Invalid(format!("image `{image}` is {missing}")))
            }
            _ => Err(Error::Invalid(format!(
                "unexpected prerequisite check result for `{image}`"
            ))),
        }
    }
}
