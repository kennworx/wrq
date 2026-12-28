//! Docker-compatible command dispatch through the container engine.
//! Translates supported CLI-shaped actions into bounded engine API calls.

use super::{
    engine_cp, io, io_timed_out, list_by_labels_via_engine, Duration, Error, Output, Result,
};

pub(super) fn ok_empty_output() -> Output {
    Output {
        status: std::process::ExitStatus::default(),
        stdout: Vec::new(),
        stderr: Vec::new(),
    }
}

pub(super) fn ok_bytes_output(stdout: Vec<u8>) -> Output {
    Output {
        status: std::process::ExitStatus::default(),
        stdout,
        stderr: Vec::new(),
    }
}

pub(super) fn for_each_id<T>(
    ids: &[String],
    mut op: impl FnMut(&str) -> io::Result<T>,
) -> io::Result<()> {
    for id in ids {
        op(id)?;
    }
    Ok(())
}

pub(super) fn engine_container_lifecycle(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
    bound: Duration,
) -> Option<io::Result<()>> {
    match args {
        [action, ids @ ..] if action == "pause" && !ids.is_empty() => {
            Some(for_each_id(ids, |id| engine.pause_container(id, bound)))
        }
        [action, ids @ ..] if action == "unpause" && !ids.is_empty() => {
            Some(for_each_id(ids, |id| engine.unpause_container(id, bound)))
        }
        [action, ids @ ..] if action == "stop" && !ids.is_empty() && !ids[0].starts_with('-') => {
            Some(for_each_id(ids, |id| {
                engine.stop_container(id, None, bound)
            }))
        }
        [action, flag, timeout, ids @ ..]
            if action == "stop" && (flag == "-t" || flag == "--time") && !ids.is_empty() =>
        {
            timeout
                .parse::<u64>()
                .ok()
                .map(|secs| for_each_id(ids, |id| engine.stop_container(id, Some(secs), bound)))
        }
        _ => None,
    }
}

pub(super) fn engine_container_update(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
    bound: Duration,
) -> Option<io::Result<()>> {
    match args {
        [action, flag1, cpuset, flag2, cpus, ids @ ..]
            if action == "update"
                && flag1 == "--cpuset-cpus"
                && flag2 == "--cpus"
                && !ids.is_empty() =>
        {
            cpus.parse::<u64>().ok().map(|n| {
                let nano = n.saturating_mul(1_000_000_000);
                for_each_id(ids, |id| engine.update_resources(id, cpuset, nano, bound))
            })
        }
        [action, flag, cpuset, ids @ ..]
            if action == "update" && flag == "--cpuset-cpus" && !ids.is_empty() =>
        {
            Some(for_each_id(ids, |id| {
                engine.update_cpuset(id, cpuset, bound)
            }))
        }
        _ => None,
    }
}

pub(super) fn engine_container_rm(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
    bound: Duration,
) -> Option<io::Result<()>> {
    match args {
        [action, flag1, flag2, ids @ ..]
            if action == "rm"
                && (flag1 == "-f" || flag1 == "--force")
                && (flag2 == "-v" || flag2 == "--volumes")
                && !ids.is_empty() =>
        {
            Some(for_each_id(ids, |id| {
                engine.remove_container(id, true, true, bound)
            }))
        }
        [action, flag, ids @ ..]
            if action == "rm" && (flag == "-f" || flag == "--force") && !ids.is_empty() =>
        {
            Some(for_each_id(ids, |id| {
                engine.remove_container(id, true, false, bound)
            }))
        }
        [kind, action, flag, ids @ ..]
            if kind == "container"
                && action == "rm"
                && (flag == "-f" || flag == "--force")
                && !ids.is_empty() =>
        {
            Some(for_each_id(ids, |id| {
                engine.remove_container(id, true, false, bound)
            }))
        }
        _ => None,
    }
}

pub(super) fn engine_container_action(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
    bound: Duration,
) -> Option<io::Result<()>> {
    engine_container_lifecycle(engine, args, bound)
        .or_else(|| engine_container_update(engine, args, bound))
        .or_else(|| engine_container_rm(engine, args, bound))
}

pub(super) fn engine_volume_create(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
    bound: Duration,
) -> io::Result<()> {
    let mut labels = std::collections::BTreeMap::new();
    let mut name = String::new();
    let mut i = 2;
    while i < args.len() {
        if args[i] == "--label" && i + 1 < args.len() {
            if let Some((k, v)) = args[i + 1].split_once('=') {
                labels.insert(k.to_owned(), v.to_owned());
            }
            i += 2;
        } else {
            name.clone_from(&args[i]);
            i += 1;
        }
    }
    engine.create_volume(&name, &labels, bound).map(|_| ())
}

pub(super) fn engine_volume_or_image_action(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
    bound: Duration,
) -> Option<Result<Output>> {
    match args {
        [kind, action, name] if kind == "volume" && action == "inspect" => {
            Some(engine_volume_inspect(engine, name, args, bound))
        }
        [kind, action, ..] if kind == "volume" && action == "create" => Some(
            engine_volume_create(engine, args, bound)
                .map(|()| ok_empty_output())
                .map_err(|error| Error::Docker(format!("docker {}: {error}", args.join(" ")))),
        ),
        [action, ..] if action == "create" => Some(
            engine
                .create_container(args, bound)
                .map_err(|error| Error::Docker(format!("docker {}: {error}", args.join(" "))))
                .and_then(|out| {
                    if out.status.success() {
                        Ok(out)
                    } else {
                        Err(Error::Docker(format!(
                            "docker {}: {}",
                            args.join(" "),
                            String::from_utf8_lossy(&out.stderr).trim()
                        )))
                    }
                }),
        ),
        [action, flag, id] if action == "start" && flag == "--attach" => {
            Some(engine_start_attach(engine, id, args, bound))
        }
        [kind, action, ..] if kind == "image" && action == "prune" => {
            let until = args
                .windows(2)
                .find_map(|pair| {
                    (pair[0] == "--filter")
                        .then(|| pair[1].strip_prefix("until="))
                        .flatten()
                })
                .unwrap_or("24h");
            Some(
                engine
                    .prune_dangling_images(until, bound)
                    .map(|()| ok_empty_output())
                    .map_err(|error| Error::Docker(format!("docker {}: {error}", args.join(" ")))),
            )
        }
        [action, source, target] if action == "tag" => Some(
            engine
                .tag_image(source, target, bound)
                .map(|()| ok_empty_output())
                .map_err(|error| Error::Docker(format!("docker {}: {error}", args.join(" ")))),
        ),
        [kind, action, rest @ ..] if kind == "image" && action == "rm" => {
            let ids: Vec<String> = rest
                .iter()
                .filter(|arg| !arg.starts_with('-'))
                .cloned()
                .collect();
            Some(
                for_each_id(&ids, |id| engine.delete_image(id, bound))
                    .map(|()| ok_empty_output())
                    .map_err(|error| Error::Docker(format!("docker {}: {error}", args.join(" ")))),
            )
        }
        _ => None,
    }
}

pub(super) fn engine_volume_inspect(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    name: &str,
    args: &[String],
    bound: Duration,
) -> Result<Output> {
    let vol = engine
        .inspect_volume(name, bound)
        .map_err(|error| Error::Docker(format!("docker {}: {error}", args.join(" "))))?;
    let Some(val) = vol else {
        return Err(Error::Docker(format!(
            "docker volume inspect {name}: Error: no such volume"
        )));
    };
    let body = serde_json::to_vec(&[val])
        .map_err(|error| Error::Docker(format!("docker {}: {error}", args.join(" "))))?;
    Ok(ok_bytes_output(body))
}

pub(super) fn engine_start_attach(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    id: &str,
    args: &[String],
    bound: Duration,
) -> Result<Output> {
    let output = engine
        .start_attach(id, bound)
        .map_err(|error| Error::Docker(format!("docker {}: {error}", args.join(" "))))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(Error::Docker(format!(
            "docker {} exited {}: {}",
            args.join(" "),
            output.status,
            detail.trim()
        )));
    }
    Ok(output)
}

pub(super) fn engine_ps_or_inspect(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
    bound: Duration,
) -> Option<Result<Output>> {
    if (args.len() >= 2 && args[0] == "container" && args[1] == "ls")
        || args.first().map(String::as_str) == Some("ps")
    {
        return Some(engine_list_containers_cli(engine, args));
    }
    if args.len() >= 2 && args[0] == "inspect" && !args[1].starts_with('-') {
        return Some(engine_inspect_containers_cli(engine, &args[1..], bound));
    }
    if args.len() == 5
        && args[0] == "image"
        && args[1] == "inspect"
        && args[2] == "--format"
        && args[3] == "{{.Id}}"
    {
        return Some(engine_image_inspect_id(engine, &args[4], bound));
    }
    if args.len() == 3 && args[0] == "image" && args[1] == "inspect" {
        return Some(engine_image_inspect_json(engine, &args[2], bound));
    }
    if args.len() == 3
        && args[0] == "info"
        && args[1] == "--format"
        && args[2] == "{{.DockerRootDir}}"
    {
        return Some(engine_info_root_dir(engine, bound));
    }
    None
}

pub(super) fn engine_list_containers_cli(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
) -> Result<Output> {
    let mut label_filters: Vec<(&str, &str)> = Vec::new();
    let mut i = if args[0] == "ps" { 1 } else { 2 };
    while i < args.len() {
        if args[i] == "--filter" && i + 1 < args.len() {
            if let Some(expr) = args[i + 1].strip_prefix("label=") {
                if let Some((k, v)) = expr.split_once('=') {
                    label_filters.push((k, v));
                }
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    let ids = list_by_labels_via_engine(engine, "container", &label_filters)?;
    let mut text = ids.join("\n");
    if !text.is_empty() {
        text.push('\n');
    }
    Ok(ok_bytes_output(text.into_bytes()))
}

pub(super) fn engine_inspect_containers_cli(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    targets: &[String],
    bound: Duration,
) -> Result<Output> {
    let mut values = Vec::with_capacity(targets.len());
    for target in targets {
        match engine.inspect_container(target, bound) {
            Ok(Some(bytes)) => {
                let val: serde_json::Value =
                    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
                values.push(val);
            }
            Ok(None) => {
                return Err(Error::Docker(format!(
                    "docker inspect {target}: Error: No such object: {target}"
                )));
            }
            Err(error) => return Err(Error::Docker(error.to_string())),
        }
    }
    Ok(ok_bytes_output(
        serde_json::to_vec(&values).unwrap_or_default(),
    ))
}

pub(super) fn engine_image_inspect_id(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    reference: &str,
    bound: Duration,
) -> Result<Output> {
    match engine.inspect_image(reference, bound) {
        Ok(Some(val)) => {
            let id = val
                .get("Id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            Ok(ok_bytes_output(format!("{id}\n").into_bytes()))
        }
        Ok(None) => Err(Error::Docker(format!(
            "docker image inspect --format {{{{.Id}}}} {reference}: Error: No such image: {reference}"
        ))),
        Err(error) => Err(Error::Docker(error.to_string())),
    }
}

pub(super) fn engine_image_inspect_json(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    reference: &str,
    bound: Duration,
) -> Result<Output> {
    match engine.inspect_image(reference, bound) {
        Ok(Some(val)) => Ok(ok_bytes_output(
            serde_json::to_vec(&vec![val]).unwrap_or_default(),
        )),
        Ok(None) => Err(Error::Docker(format!(
            "docker image inspect {reference}: Error: No such image: {reference}"
        ))),
        Err(error) => Err(Error::Docker(error.to_string())),
    }
}

pub(super) fn engine_info_root_dir(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    bound: Duration,
) -> Result<Output> {
    let info = engine
        .daemon_info(bound)
        .map_err(|error| Error::Docker(error.to_string()))?;
    let root = info
        .get("DockerRootDir")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    Ok(ok_bytes_output(format!("{root}\n").into_bytes()))
}

pub(super) fn command_via_engine(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    args: &[String],
    bound: Duration,
) -> Option<Result<Output>> {
    if let Some(outcome) = engine_container_action(engine, args, bound) {
        return Some(outcome.map(|()| ok_empty_output()).map_err(|error| {
            if io_timed_out(&error) {
                Error::Io(error)
            } else {
                Error::Docker(format!("docker {}: {error}", args.join(" ")))
            }
        }));
    }
    if let Some(res) = engine_volume_or_image_action(engine, args, bound) {
        return Some(res);
    }
    if args.len() == 3 && args[0] == "cp" {
        if let Some(res) = engine_cp(engine, &args[1], &args[2], bound) {
            return Some(res);
        }
    }
    engine_ps_or_inspect(engine, args, bound)
}
