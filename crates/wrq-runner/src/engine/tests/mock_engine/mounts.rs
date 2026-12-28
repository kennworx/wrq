fn compose_parse_mounts(
    project: &str,
    service_def: &serde_json::Value,
    doc: &serde_json::Value,
) -> Vec<serde_json::Value> {
    let mut mounts = Vec::new();
    let Some(vols) = service_def
        .get("volumes")
        .and_then(serde_json::Value::as_array)
    else {
        return mounts;
    };
    let top_volumes = doc.get("volumes").and_then(serde_json::Value::as_object);
    for entry in vols {
        if let Some(m) = parse_compose_mount_entry(project, top_volumes, entry) {
            mounts.push(m);
        }
    }
    mounts
}

fn parse_compose_mount_entry(
    project: &str,
    top_volumes: Option<&serde_json::Map<String, serde_json::Value>>,
    entry: &serde_json::Value,
) -> Option<serde_json::Value> {
    if let Some(spec) = entry.as_str() {
        let parts: Vec<&str> = spec.split(':').collect();
        let [src, dst, ..] = parts.as_slice() else {
            return None;
        };
        if !src.starts_with('/') && !src.starts_with('.') {
            return Some(serde_json::json!({
                "Type": "volume",
                "Name": resolve_top_volume_name(project, top_volumes, src),
                "Destination": dst,
            }));
        }
        let rw = parts.get(2).is_none_or(|m| *m != "ro");
        return Some(serde_json::json!({
            "Type": "bind",
            "Source": src,
            "Destination": dst,
            "RW": rw,
        }));
    }
    let obj = entry.as_object()?;
    let mtype = obj
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    if mtype == "volume" {
        let src = obj.get("source").and_then(serde_json::Value::as_str)?;
        let dst = obj
            .get("target")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default();
        return Some(serde_json::json!({
            "Type": "volume",
            "Name": resolve_top_volume_name(project, top_volumes, src),
            "Destination": dst,
        }));
    }
    if mtype == "bind" {
        let src = obj.get("source").and_then(serde_json::Value::as_str)?;
        let dst = obj.get("target").and_then(serde_json::Value::as_str)?;
        let rw = !obj
            .get("read_only")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        return Some(serde_json::json!({
            "Type": "bind",
            "Source": src,
            "Destination": dst,
            "RW": rw,
        }));
    }
    None
}

fn seed_job_bind_mount(mounts: &[serde_json::Value], dir: &Path) {
    for m in mounts {
        if m.get("Type").and_then(serde_json::Value::as_str) == Some("bind")
            && m.get("Destination").and_then(serde_json::Value::as_str) == Some("/job")
        {
            if let Some(src) = m.get("Source").and_then(serde_json::Value::as_str) {
                let src_p = Path::new(src);
                if src_p.is_dir() {
                    copy_dir_all(src_p, &dir.join("job"));
                }
            }
        }
    }
}

fn compose_prepare_log_config(
    service_name: &str,
    service_def: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let log_config = service_def.get("logging").map_or_else(
        || serde_json::json!({"Type": "json-file", "Config": {}}),
        |lg| {
            serde_json::json!({
                "Type": lg.get("driver").and_then(serde_json::Value::as_str).unwrap_or("json-file"),
                "Config": lg.get("options").cloned().unwrap_or_else(|| serde_json::json!({})),
            })
        },
    );
    if log_config.get("Type").and_then(serde_json::Value::as_str) != Some("k8s-file") {
        return Ok(log_config);
    }
    let Some(path_str) = log_config
        .pointer("/Config/path")
        .and_then(serde_json::Value::as_str)
    else {
        return Ok(log_config);
    };
    if let Ok(refuse) = std::env::var("FAKE_DOCKER_REFUSE_LOG_PATH") {
        if !refuse.is_empty() && (service_name == refuse || path_str.contains(&refuse)) {
            return Err(format!(
                "Error response from daemon: invalid log driver: refused log path {path_str}\n"
            ));
        }
    }
    if let Some(host_log) = resolve_host_log_path(path_str) {
        if let Some(parent) = host_log.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&host_log);
    }
    Ok(log_config)
}

fn resolve_host_log_path(path_str: &str) -> Option<PathBuf> {
    if let Some(rel) = path_str.strip_prefix("/dev/shm/wrq/") {
        return std::env::var_os("WRQ_JOB_LOG_MOUNT").map(|mount| PathBuf::from(mount).join(rel));
    }
    let host_dir = PathBuf::from(std::env::var_os("WRQ_JOB_LOG_HOST_DIR")?);
    if let Some(rel) = path_str
        .strip_prefix(&*host_dir.to_string_lossy())
        .map(|s| s.trim_start_matches('/'))
    {
        std::env::var_os("WRQ_JOB_LOG_MOUNT")
            .map(|mount| PathBuf::from(mount).join(rel))
            .or_else(|| Some(PathBuf::from(path_str)))
    } else {
        Some(PathBuf::from(path_str))
    }
}

fn compose_config_env(service_def: &serde_json::Value) -> Vec<String> {
    let mut out = Vec::new();
    match service_def.get("environment") {
        Some(serde_json::Value::Object(map)) => {
            for (k, v) in map {
                if let Some(val) = env_value_to_string(k, v) {
                    out.push(format!("{k}={val}"));
                }
            }
        }
        Some(serde_json::Value::Array(items)) => {
            for item in items {
                if let Some(s) = item.as_str() {
                    out.push(s.to_owned());
                }
            }
        }
        _ => {}
    }
    out
}

fn env_value_to_string(key: &str, v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        serde_json::Value::Null => Some(std::env::var(key).unwrap_or_default()),
        _ => None,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "assembles inspect JSON for a newly created compose container"
)]
fn build_compose_container_inspect(
    id: &str,
    container_name: &str,
    image: &str,
    image_id: &str,
    labels: &serde_json::Map<String, serde_json::Value>,
    mounts: &[serde_json::Value],
    log_config: &serde_json::Value,
    net_name: &str,
    config_env: &[String],
    service_def: &serde_json::Value,
) -> serde_json::Value {
    let workdir = service_def
        .get("working_dir")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("/");
    let nano_cpus = service_def.get("cpus").map_or(0, parse_compose_nano_cpus);
    let memory = service_def.get("mem_limit").map_or(0, parse_compose_bytes);
    let cgroup_parent = service_def
        .get("cgroup_parent")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let mut ctr_networks = serde_json::Map::new();
    ctr_networks.insert(net_name.to_owned(), serde_json::json!({}));
    serde_json::json!({
        "Id": id,
        "Name": format!("/{container_name}"),
        "Image": image_id,
        "Mounts": mounts,
        "Config": {
            "Image": image,
            "Labels": labels,
            "WorkingDir": workdir,
            "User": service_def.get("user").and_then(serde_json::Value::as_str).unwrap_or(""),
            "Cmd": service_def.get("command").cloned().unwrap_or(serde_json::Value::Null),
            "Env": config_env,
        },
        "HostConfig": {
            "CpusetCpus": service_def.get("cpuset").and_then(serde_json::Value::as_str).unwrap_or(""),
            "NanoCpus": nano_cpus,
            "Memory": memory,
            "CgroupParent": cgroup_parent,
            "LogConfig": log_config,
            "RestartPolicy": { "Name": "no", "MaximumRetryCount": 0 },
        },
        "State": {
            "Status": "created",
            "Running": false,
            "Paused": false,
            "OOMKilled": false,
            "ExitCode": 0,
            "Error": "",
            "StartedAt": "0001-01-01T00:00:00Z",
            "FinishedAt": "",
        },
        "NetworkSettings": { "Networks": ctr_networks },
    })
}

fn register_compose_resources(
    state: &mut MockEngineState,
    net_name: &str,
    labels: &serde_json::Map<String, serde_json::Value>,
    mounts: &[serde_json::Value],
) {
    let net_id = synthetic_digest(&format!("net:{net_name}"))
        .trim_start_matches("sha256:")
        .to_owned();
    state.networks.entry(net_id.clone()).or_insert_with(|| {
        serde_json::json!({
            "Id": net_id,
            "Name": net_name,
            "Labels": labels,
        })
    });
    for mount in mounts {
        if mount.get("Type").and_then(serde_json::Value::as_str) == Some("volume") {
            if let Some(vname) = mount.get("Name").and_then(serde_json::Value::as_str) {
                state.volumes.entry(vname.to_owned()).or_insert_with(|| {
                    serde_json::json!({
                        "Name": vname,
                        "Labels": labels,
                        "CreatedAt": "2026-01-01T00:00:00Z",
                    })
                });
            }
        }
    }
}

fn resolve_named_volume_dir(
    root: &Path,
    project: &str,
    top_volumes: Option<&serde_json::Map<String, serde_json::Value>>,
    key: &str,
) -> PathBuf {
    let vdir = top_volumes
        .and_then(|tv| tv.get(key))
        .and_then(|v| v.pointer("/driver_opts/device"))
        .and_then(serde_json::Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let vol_name = resolve_top_volume_name(project, top_volumes, key);
            root.join("volumes").join(vol_name)
        });
    let _ = fs::create_dir_all(&vdir);
    vdir
}

fn resolve_start_mount_entry<'a>(
    root: &Path,
    project: &str,
    top_volumes: Option<&serde_json::Map<String, serde_json::Value>>,
    entry: &'a serde_json::Value,
) -> Option<(PathBuf, &'a str)> {
    if let Some(spec) = entry.as_str() {
        let parts: Vec<&str> = spec.split(':').collect();
        if parts.len() >= 2 && parts[0].starts_with('/') {
            return Some((PathBuf::from(parts[0]), parts[1]));
        }
        if parts.len() >= 2 && !parts[0].starts_with('.') && parts[1].starts_with('/') {
            let vdir = resolve_named_volume_dir(root, project, top_volumes, parts[0]);
            return Some((vdir, parts[1]));
        }
        return None;
    }
    let obj = entry.as_object()?;
    let mtype = obj
        .get("type")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("");
    let s = obj.get("source").and_then(serde_json::Value::as_str)?;
    let t = obj.get("target").and_then(serde_json::Value::as_str)?;
    match mtype {
        "bind" => Some((PathBuf::from(s), t)),
        "volume" => Some((resolve_named_volume_dir(root, project, top_volumes, s), t)),
        _ => None,
    }
}

fn link_start_mount(workdir: &Path, src: &Path, dst: &str) {
    if dst == "/job" {
        if !workdir.join("job").exists() && src.is_dir() {
            copy_dir_all(src, &workdir.join("job"));
        }
        return;
    }
    if !src.is_absolute() || !src.exists() {
        return;
    }
    let rel = dst.trim_start_matches('/');
    if rel.is_empty() {
        return;
    }
    let link = workdir.join(rel);
    let has_copied = link.is_dir()
        && !link.is_symlink()
        && fs::read_dir(&link)
            .ok()
            .and_then(|mut it| it.next())
            .is_some();
    if has_copied {
        return;
    }
    if let Some(parent) = link.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if link.is_symlink() {
        let _ = fs::remove_file(&link);
    } else if link.is_dir() {
        let _ = fs::remove_dir_all(&link);
    }
    let _ = std::os::unix::fs::symlink(src, &link);
}

fn resolve_compose_program(
    program: &str,
    workdir: &Path,
    image_dir: Option<&Path>,
    envs: &[(String, String)],
) -> String {
    if program == "wrq" {
        for candidate in [
            workdir.join("opt/wrq/bin/wrq"),
            workdir.join("usr/local/bin/wrq"),
        ] {
            if candidate.exists() {
                return candidate.to_string_lossy().into_owned();
            }
        }
        return image_dir
            .map(|d| d.join("usr/local/bin/wrq"))
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().into_owned())
            .or_else(|| {
                envs.iter()
                    .find(|(k, _)| k == "WRQ_TEST_BIN")
                    .map(|(_, v)| v.clone())
            })
            .unwrap_or_else(|| program.to_owned());
    }
    if program.starts_with('/') {
        let rel = program.trim_start_matches('/');
        let in_container = workdir.join(rel);
        if in_container.exists() {
            return in_container.to_string_lossy().into_owned();
        }
        if let Some(in_image) = image_dir.map(|d| d.join(rel)).filter(|p| p.exists()) {
            return in_image.to_string_lossy().into_owned();
        }
    }
    program.to_owned()
}

fn rewrite_work_paths(input: &str, wd_str: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find("/work/") {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + "/work/".len()..];
        let is_host_repo = after.starts_with("tmp/")
            || after.starts_with("target/")
            || after.starts_with("crates/")
            || after.starts_with("just/")
            || after.starts_with("ui/")
            || after.starts_with("contracts/");
        if is_host_repo {
            out.push_str("/work/");
        } else {
            out.push_str(wd_str);
            out.push_str("/work/");
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

fn is_system_mount_target(t: &str) -> bool {
    matches!(
        t,
        "" | "/"
            | "/data"
            | "/tmp"
            | "/usr"
            | "/bin"
            | "/etc"
            | "/var"
            | "/opt"
            | "/proc"
            | "/sys"
            | "/dev"
            | "/job"
            | "/work"
            | "/run"
    ) || t.starts_with("/job/")
        || t.starts_with("/opt/")
        || t.starts_with("/usr/")
        || t.starts_with("/var/")
        || t.starts_with("/etc/")
        || t.starts_with("/tmp/")
        || t.starts_with("/run/")
}

fn rewrite_mounted_targets(mut s: String, wd_str: &str, mounted_targets: &[String]) -> String {
    for target in mounted_targets {
        let t = target.trim_end_matches('/');
        if is_system_mount_target(t) {
            continue;
        }
        let prefix = format!("{t}/");
        if s.starts_with(&prefix) {
            s = format!("{wd_str}{s}");
        } else {
            for delim in [' ', '>', '<', '=', '"', '\''] {
                let pat = format!("{delim}{prefix}");
                if s.contains(&pat) {
                    s = s.replace(&pat, &format!("{delim}{wd_str}{prefix}"));
                }
            }
        }
    }
    s
}

fn rewrite_compose_args(
    prog_args: &[String],
    workdir: &Path,
    job_dir: &Path,
    image_dir: Option<&Path>,
    mounted_targets: &[String],
) -> Vec<String> {
    let wd_str = workdir.to_string_lossy();
    let job_str = job_dir.to_string_lossy();
    let opt_wrq_str = image_dir.map(|d| d.join("opt/wrq").to_string_lossy().into_owned());
    prog_args
        .iter()
        .map(|a| match a.as_str() {
            "/job" => job_str.to_string(),
            "/opt/wrq" => opt_wrq_str.clone().unwrap_or_else(|| a.clone()),
            "/work" => format!("{wd_str}/work"),
            _ => {
                let s = a
                    .replace("/release", &format!("{wd_str}/release"))
                    .replace("/tmp/go", &format!("{wd_str}/tmp/go"))
                    .replace("/job/", &format!("{job_str}/"))
                    .replace("/run/", &format!("{wd_str}/run/"))
                    .replace("/data/", &format!("{wd_str}/data/"));
                let s = rewrite_mounted_targets(s, &wd_str, mounted_targets);
                rewrite_work_paths(&s, &wd_str)
            }
        })
        .collect()
}

fn resolve_service_cwd(workdir: &Path, service_def: &serde_json::Value) -> PathBuf {
    let svc_workdir = service_def
        .get("working_dir")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("/");
    let rel = svc_workdir.trim_start_matches('/');
    if rel.is_empty() {
        workdir.to_path_buf()
    } else {
        let d = workdir.join(rel);
        let _ = fs::create_dir_all(&d);
        d
    }
}

fn collect_service_envs(
    envs: &[(String, String)],
    service_def: &serde_json::Value,
) -> Vec<(String, String)> {
    let mut service_envs = envs.to_vec();
    match service_def.get("environment") {
        Some(serde_json::Value::Object(map)) => {
            for (k, v) in map {
                if let Some(val) = env_value_to_string(k, v) {
                    service_envs.push((k.clone(), val));
                }
            }
        }
        Some(serde_json::Value::Array(items)) => {
            for item in items {
                if let Some(s) = item.as_str() {
                    if let Some((k, v)) = s.split_once('=') {
                        service_envs.push((k.to_owned(), v.to_owned()));
                    } else if let Ok(v) = std::env::var(s) {
                        service_envs.push((s.to_owned(), v));
                    }
                }
            }
        }
        _ => {}
    }
    service_envs
}

fn apply_image_path(cmd: &mut Command, image_dir: Option<&Path>, envs: &[(String, String)]) {
    let Some(idir) = image_dir else {
        return;
    };
    let existing_path = envs
        .iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v.clone())
        .or_else(|| std::env::var("PATH").ok())
        .unwrap_or_default();
    cmd.env(
        "PATH",
        format!(
            "{}:{}:{}:{}:{}",
            idir.join("usr/local/bin").display(),
            idir.join("usr/bin").display(),
            idir.join("bin").display(),
            idir.join("opt/wrq").display(),
            existing_path
        ),
    );
}
