//! Image build execution, output capture and alias publication.
//! Contains a build generation and records image-use coverage before publishing success.

use super::{
    alias_lock, fs, io, lock, retain, BTreeMap, BTreeSet, BufReader, Build, BuildCoverage,
    BuildFailure, Command, Duration, EngineExit, Error, ImageUseCoverage, ImageUseScope, Path,
    PathBuf, Result, Stdio, VecDeque,
};

pub(super) struct Alias {
    pub(super) reference: String,
    pub(super) project: String,
    pub(super) image: String,
    pub(super) instance: String,
    pub(super) lock_path: PathBuf,
    pub(super) claims: crate::Claims,
}

impl Alias {
    pub(super) fn publish(&self) -> Result<()> {
        self.with_publication_guard(|| self.move_if_owned())
    }

    pub(super) fn with_publication_guard(
        &self,
        publish: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        use crate::docker::{text, volume_labels, words};
        // This durable claim elects a runner, not a build; the OS releases build locks on exit.
        let claim = "wrq-base-image-alias-publisher";
        text(&words(&[
            "volume",
            "create",
            "--label",
            "wrq.managed=true",
            "--label",
            "wrq.persistent=true",
            "--label",
            &format!("wrq.alias.runner={}", self.instance),
            "--label",
            &format!("wrq.created={}", crate::runner::now()),
            claim,
        ]))?;
        if volume_labels(claim, None)?
            .get("wrq.alias.runner")
            .and_then(serde_json::Value::as_str)
            != Some(&self.instance)
        {
            return Err(Error::Invalid(
                format!("only one alias-publishing runner per Docker engine; if the old publisher cannot publish again, clear the claim on this engine with `docker volume rm {claim}`"),
            ));
        }
        let file = alias_lock(&self.lock_path)?;
        file.lock()?;
        publish()
    }

    pub(super) fn move_if_owned(&self) -> Result<()> {
        use crate::docker::{image_not_found, parse_image_inspection, text, words};
        match text(&words(&["image", "inspect", &self.reference])) {
            Ok(json) => {
                let images = parse_image_inspection(&json)?;
                let existing = images
                    .first()
                    .ok_or_else(|| Error::Invalid("empty alias inspection".into()))?;
                self.claims.ensure_not_sweep_reserved(&existing.id)?;
                let labels = &existing.labels;
                let owner = labels.get("wrq.alias.project").map(String::as_str);
                if labels.get("wrq.managed").map(String::as_str) != Some("true")
                    || owner != Some(&self.project)
                {
                    return Err(Error::Invalid(format!("existing tag belongs to {:?} or is unmanaged; only managed tags owned by {:?} can be moved", owner.unwrap_or("no recorded project"), self.project)));
                }
            }
            Err(Error::Docker(message)) if image_not_found(&message) => (),
            Err(error) => return Err(error),
        }
        let source = crate::docker::inspect_images(std::slice::from_ref(&self.image))?
            .pop()
            .ok_or_else(|| Error::Invalid(format!("alias source {} is unavailable", self.image)))?;
        self.claims.ensure_not_sweep_reserved(&source.id)?;
        text(&words(&["tag", &source.id, &self.reference])).map(drop)
    }
}

pub(super) fn contain_build(
    command: &mut Command,
    build: &Build,
    helper: Option<&Path>,
    instance: &str,
    key: &str,
    generation: u64,
    iidfile: PathBuf,
) -> io::Result<()> {
    if let Some(helper) = helper {
        if let Some(group) = crate::image_build_group::BuildGroup::create(
            helper, instance, key, generation, iidfile,
        )? {
            command.args(["--cgroup-parent", &group.parent]);
            command.arg("--iidfile").arg(&group.iidfile);
            eprintln!("wrq: build {key}/{generation} owns slice {}", group.unit);
            lock(&build.control().state).group = Some(group);
        }
    }
    Ok(())
}

pub(super) struct PreparedUses {
    pub(super) root: PathBuf,
    pub(super) project: String,
    pub(super) job: String,
    pub(super) tag: String,
    pub(super) key: String,
    pub(super) generation: u64,
    pub(super) service_images: BTreeSet<String>,
}

impl PreparedUses {
    pub(super) fn site(&self) -> crate::image_uses::UseSite<'_> {
        crate::image_uses::UseSite {
            root: &self.root,
            project: &self.project,
            job: &self.job,
            scope: crate::image_uses::Scope::Build {
                key: &self.key,
                generation: self.generation,
            },
        }
    }

    pub(super) fn bases(&self, image: &crate::job_image::JobImage) {
        let mut references = self.service_images.clone();
        if let Ok(recipe) = fs::read_to_string(&image.dockerfile) {
            references.extend(crate::job_image::bases(&recipe, &image.options).into_values());
        }
        self.site().bases(references);
    }
}

pub(super) fn run(
    command: Command,
    build: &Build,
    path: &Path,
    cap: usize,
    source: tempfile::TempDir,
    alias: Option<Alias>,
    (job_image, uses, coverage): (
        &crate::job_image::JobImage,
        Option<&PreparedUses>,
        &BuildCoverage,
    ),
) {
    let mut tail = VecDeque::new();
    let mut exit = EngineExit::NotLaunched;
    let mut sequence = 0;
    let mut log = |line: &str| {
        sequence = retain(
            format!("{line}\n").as_bytes(),
            build,
            path,
            cap,
            &mut tail,
            sequence,
        )?;
        Ok(())
    };
    let result = match job_image.check(&mut log) {
        Ok(()) => coverage.begin().and_then(|scope| {
            if let Some(uses) = uses {
                uses.bases(job_image);
            }
            let result = capture(command, build, path, cap, &mut tail, &mut exit, sequence);
            settle_build_coverage(scope, exit, build);
            result
        }),
        Err(error) => {
            let _logged = log(&error.to_string());
            Err(io::Error::other(error))
        }
    };
    if let (Some(uses), Ok((_, Some(id)))) = (uses, &result) {
        uses.site().built(vec![(id.clone(), uses.tag.clone())]);
    }
    let settled = exit != EngineExit::Unknown;
    let control = build.control();
    let group = {
        let mut state = lock(&control.state);
        state.exit = Some(exit);
        control.ended.notify_all();
        // On a lost client the engine could still enter another step. Do not drop its cgroup.
        if settled {
            state.group.take()
        } else {
            None
        }
    };
    if let Some(group) = group {
        let removed = group.remove();
        lock(&control.state).removed = Some(removed);
        control.ended.notify_all();
    }
    let warning = result
        .as_ref()
        .ok()
        .zip(alias)
        .and_then(|(&(sequence, _), alias)| {
            let error = alias.publish().err()?;
            let line = format!(
                "wrq: warning: could not publish base image alias {}: {error}",
                alias.reference
            );
            let _logged = retain(
                format!("{line}\n").as_bytes(),
                build,
                path,
                cap,
                &mut tail,
                sequence,
            );
            Some(line)
        });
    drop(source);
    build.finish(
        result.map(drop).map_err(|error| {
            let tail: Vec<_> = tail.into();
            let mut message = format!("image build failed: {error}");
            if !tail.is_empty() {
                message.push('\n');
                message.push_str(&tail.join("\n"));
            }
            BuildFailure { message, tail }
        }),
        warning,
        settled,
    );
}

pub(super) fn settle_build_coverage(
    scope: Option<(&ImageUseCoverage, ImageUseScope)>,
    exit: EngineExit,
    build: &Build,
) {
    let Some((journal, scope)) = scope else {
        return;
    };
    // Uncontained success is inferred from the CLI status. Only the contained path
    // checks an engine output ID, which proves termination but not the inputs used.
    let settled = match exit {
        EngineExit::NotLaunched | EngineExit::Rejected => true,
        EngineExit::Succeeded => lock(&build.control().state).group.is_some(),
        EngineExit::Unknown => false,
    };
    if settled && scope.is_individual() {
        if let Err(error) = journal.settle_unknown(scope) {
            eprintln!("wrq: could not settle prepared-build image-use coverage: {error}");
        }
    }
}

// Suppress Docker's argument injection without masking Dockerfile defaults. Preserve
// named contexts, default-context TLS files and registry credentials.
pub(super) fn build_client_config() -> io::Result<tempfile::TempDir> {
    use std::os::unix::fs::PermissionsExt;
    let source = std::env::var_os("DOCKER_CONFIG")
        .filter(|value| !value.is_empty())
        .map_or_else(
            || std::env::home_dir().unwrap_or_default().join(".docker"),
            PathBuf::from,
        );
    let source = std::path::absolute(source)?;
    let snapshot = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()?;
    match fs::read(source.join("config.json")) {
        Ok(bytes) => {
            let mut config: BTreeMap<String, serde_json::Value> = serde_json::from_slice(&bytes)?;
            config.retain(|name, _| !name.eq_ignore_ascii_case("proxies"));
            serde_json::to_writer(
                fs::File::create(snapshot.path().join("config.json"))?,
                &config,
            )?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    for name in ["contexts", "ca.pem", "cert.pem", "key.pem"] {
        std::os::unix::fs::symlink(source.join(name), snapshot.path().join(name))?;
    }
    Ok(snapshot)
}

pub(super) fn capture(
    mut command: Command,
    build: &Build,
    path: &Path,
    cap: usize,
    tail: &mut VecDeque<String>,
    exit: &mut EngineExit,
    sequence: u64,
) -> io::Result<(u64, Option<String>)> {
    if let Some(engine) = crate::engine::container_engine::test_engine() {
        let iidfile = lock(&build.control().state)
            .group
            .as_ref()
            .map(|group| group.iidfile.clone());
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        lock(&build.0).process_running = true;
        *exit = EngineExit::Unknown;
        let mut live_seq = sequence;
        let mut on_line = |line: &str| {
            let mut bytes = line.as_bytes().to_vec();
            if !bytes.ends_with(b"\n") {
                bytes.push(b'\n');
            }
            if let Ok(next) = retain(io::Cursor::new(bytes), build, path, cap, tail, live_seq) {
                live_seq = next;
            }
        };
        let result =
            engine.build_image_streaming(&args, &[], Duration::from_secs(3600), &mut on_line);
        lock(&build.0).process_running = false;
        let output = result?;
        let rejected = iidfile.is_some()
            && crate::image_build_group::relay_stderr(io::Cursor::new(&output.stderr), io::sink())
                .unwrap_or(false);
        let mut combined = output.stdout;
        combined.extend_from_slice(&output.stderr);
        let sequence = retain(io::Cursor::new(combined), build, path, cap, tail, live_seq)?;
        let image_id = iidfile
            .as_deref()
            .and_then(crate::image_build_group::image_id);
        let succeeded = iidfile
            .as_ref()
            .map_or_else(|| output.status.success(), |_| image_id.is_some());
        if succeeded {
            *exit = EngineExit::Succeeded;
        } else if rejected && !output.status.success() {
            *exit = EngineExit::Rejected;
        }
        return if !output.status.success() {
            Err(io::Error::other(output.status.to_string()))
        } else if succeeded {
            Ok((sequence, image_id))
        } else {
            Err(io::Error::other(
                "engine result unconfirmed: no verified image ID",
            ))
        };
    }
    let config = build_client_config()?;
    let (reader, writer) = io::pipe()?;
    let iidfile = lock(&build.control().state)
        .group
        .as_ref()
        .map(|group| group.iidfile.clone());
    let stderr = if iidfile.is_some() {
        Stdio::piped()
    } else {
        Stdio::from(writer.try_clone()?)
    };
    let mut child = command
        .env("DOCKER_CONFIG", config.path())
        .stdin(Stdio::null())
        .stdout(writer.try_clone()?)
        .stderr(stderr)
        .spawn()?;
    lock(&build.0).process_running = true;
    *exit = EngineExit::Unknown;
    drop(command);
    let receipt = child.stderr.take().map(|stderr| {
        crate::spawn_named("build-stderr", move || {
            crate::image_build_group::relay_stderr(stderr, writer)
        })
    });
    let output = retain(BufReader::new(reader), build, path, cap, tail, sequence);
    let status = child.wait();
    lock(&build.0).process_running = false;
    let status = status?;
    let rejected =
        receipt.is_some_and(|task| task.join().is_ok_and(|result| result.unwrap_or(false)));
    let image_id = iidfile
        .as_deref()
        .and_then(crate::image_build_group::image_id);
    let succeeded = iidfile
        .as_ref()
        .map_or_else(|| status.success(), |_| image_id.is_some());
    if succeeded {
        *exit = EngineExit::Succeeded;
    } else if rejected && !status.success() {
        *exit = EngineExit::Rejected;
    }
    let sequence = output?;
    if !status.success() {
        Err(io::Error::other(status.to_string()))
    } else if succeeded {
        Ok((sequence, image_id))
    } else {
        Err(io::Error::other(
            "engine result unconfirmed: no verified image ID",
        ))
    }
}
