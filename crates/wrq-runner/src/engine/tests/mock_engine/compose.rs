impl MockEngine {
    fn copy_host_path_inner(&self, container: &str, src: &str, dest_path: &str) -> io::Result<()> {
        self.run_hook(&format!("cp -> {container}:{dest_path}"))?;
        let root_dir = {
            let mut state = self.lock();
            state.calls.push(format!("cp -> {container}:{dest_path}"));
            let resolved = resolve_container_id(&state, container).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("No such container: {container}"),
                )
            })?;
            state
                .container_dirs
                .get(&resolved)
                .cloned()
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::NotFound,
                        format!("No such container: {container}"),
                    )
                })?
        };
        let dest = root_dir.join(dest_path.trim_start_matches('/'));
        if let Some(dir_str) = src.strip_suffix("/.") {
            return copy_dir_rec(Path::new(dir_str), &dest);
        }
        let src_path = Path::new(src);
        if src_path.is_dir() {
            let target = if dest_path.ends_with('/') {
                dest.join(src_path.file_name().unwrap_or_default())
            } else {
                dest
            };
            return copy_dir_rec(src_path, &target);
        }
        let target = if dest_path.ends_with('/') {
            dest.join(src_path.file_name().unwrap_or_default())
        } else {
            dest
        };
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        let _ = fs::remove_file(&target);
        fs::hard_link(src_path, &target).or_else(|_| fs::copy(src_path, &target).map(|_| ()))
    }

    fn compose_run(
        &self,
        subcommand: &str,
        project: &str,
        files: &[PathBuf],
        args: &[String],
        envs: &[(String, String)],
        env_map: &BTreeMap<String, String>,
    ) -> io::Result<Output> {
        let doc = match parse_compose_files(files, env_map) {
            Ok(doc) => doc,
            Err(err) => return Ok(err_output(format!("{err}\n"))),
        };
        let services = doc
            .get("services")
            .and_then(serde_json::Value::as_object)
            .cloned()
            .unwrap_or_default();
        self.compose_ensure_top_volumes(project, &doc);
        let should_start = matches!(subcommand, "up" | "start");
        for (service_name, service_def) in &services {
            let container_name = format!("{project}-{service_name}-1");
            let id = match self.compose_get_or_create_service(
                subcommand,
                project,
                service_name,
                &container_name,
                service_def,
                &doc,
                files,
                args,
            ) {
                Ok(id) => id,
                Err(msg) => return Ok(err_output(msg)),
            };
            if should_start {
                if let Err(msg) = self.compose_start_service(
                    &id,
                    &container_name,
                    project,
                    service_def,
                    &doc,
                    envs,
                ) {
                    return Ok(err_output(msg));
                }
            }
        }
        Ok(ok_output(Vec::new()))
    }

    fn compose_ensure_top_volumes(&self, project: &str, doc: &serde_json::Value) {
        let Some(top_vols) = doc.get("volumes").and_then(serde_json::Value::as_object) else {
            return;
        };
        let mut state = self.lock();
        for (vkey, vdef) in top_vols {
            let is_external = vdef
                .get("external")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            if is_external {
                continue;
            }
            let vname = vdef
                .get("name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("{project}_{vkey}"));
            if state.volumes.contains_key(&vname) {
                continue;
            }
            let mut vlabels = serde_json::Map::new();
            vlabels.insert(
                "com.docker.compose.project".to_owned(),
                serde_json::Value::String(project.to_owned()),
            );
            merge_yaml_labels(vdef.get("labels"), &mut vlabels);
            let mountpoint = self.root.path().join("volumes").join(&vname);
            let _ = fs::create_dir_all(&mountpoint);
            state.volumes.insert(
                vname.clone(),
                serde_json::json!({
                    "Name": vname,
                    "Labels": vlabels,
                    "Mountpoint": mountpoint.to_string_lossy(),
                    "CreatedAt": "2026-01-01T00:00:00Z",
                }),
            );
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "internal helper factoring compose service creation out of MockEngine::compose"
    )]
    fn compose_get_or_create_service(
        &self,
        subcommand: &str,
        project: &str,
        service_name: &str,
        container_name: &str,
        service_def: &serde_json::Value,
        doc: &serde_json::Value,
        files: &[PathBuf],
        args: &[String],
    ) -> Result<String, String> {
        let mut state = self.lock();
        if let Some(existing) = resolve_container_id(&state, container_name) {
            return Ok(existing);
        }
        if subcommand == "start" {
            return Err(format!(
                "service \"{service_name}\" has no container to start\n"
            ));
        }
        state.next_seq += 1;
        let id = synthetic_digest(&format!("{container_name}-{}", state.next_seq))
            .trim_start_matches("sha256:")
            .to_owned();
        let dir = self.root.path().join("containers").join(&id);
        let _ = fs::create_dir_all(dir.join("job"));
        let _ = fs::create_dir_all(dir.join("work"));
        let labels = parse_labels_from_service(service_def, project, service_name);
        let has_build = service_def.get("build").is_some();
        let image = service_def
            .get("image")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if has_build {
                    format!("{project}-{service_name}:latest")
                } else {
                    "alpine:latest".to_owned()
                }
            });
        let no_build = args.iter().any(|a| a == "--no-build");
        if has_build && !no_build && resolve_image_key(&state, &image).is_none() {
            compose_build_service_image(&mut state, service_def, &labels, &image, files);
        }
        compose_validate_service(&state, service_def, doc, &image)?;
        let image_id = resolve_image_key(&state, &image).unwrap_or_else(|| image.clone());
        let mounts = compose_parse_mounts(project, service_def, doc);
        seed_job_bind_mount(&mounts, &dir);
        let log_config = compose_prepare_log_config(service_name, service_def)?;
        let net_name = doc
            .pointer("/networks/default/name")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("{project}_default"));
        let config_env = compose_config_env(service_def);
        let inspect = build_compose_container_inspect(
            &id,
            container_name,
            &image,
            &image_id,
            &labels,
            &mounts,
            &log_config,
            &net_name,
            &config_env,
            service_def,
        );
        register_compose_resources(&mut state, &net_name, &labels, &mounts);
        state
            .containers
            .insert(id.clone(), serde_json::to_vec(&inspect).unwrap());
        state.container_dirs.insert(id.clone(), dir);
        Ok(id)
    }

    fn compose_start_service(
        &self,
        id: &str,
        container_name: &str,
        project: &str,
        service_def: &serde_json::Value,
        doc: &serde_json::Value,
        envs: &[(String, String)],
    ) -> Result<(), String> {
        let cmd_args = extract_service_command(service_def);
        let (program, prog_args) = cmd_args
            .split_first()
            .map_or(("true", &[][..]), |(p, a)| (p.as_str(), a));
        let (workdir, image_dir) = self.resolve_start_dirs(id, service_def);
        self.mark_container_running(id);
        let mounted_targets = self.compose_setup_start_mounts(&workdir, project, service_def, doc);
        let resolved_program =
            resolve_compose_program(program, &workdir, image_dir.as_deref(), envs);
        let rewritten_args = rewrite_compose_args(
            prog_args,
            &workdir,
            &workdir.join("job"),
            image_dir.as_deref(),
            &mounted_targets,
        );
        let exec_cwd = resolve_service_cwd(&workdir, service_def);
        let service_envs = collect_service_envs(envs, service_def);
        let mut child_cmd = Command::new(&resolved_program);
        child_cmd
            .args(&rewritten_args)
            .current_dir(&exec_cwd)
            .envs(service_envs.iter().map(|(k, v)| (k, v)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        apply_image_path(&mut child_cmd, image_dir.as_deref(), envs);
        let child = child_cmd
            .spawn()
            .map_err(|error| format!("mock container {container_name} failed to start: {error}"))?;
        let pid = child.id();
        self.lock().container_pids.insert(id.to_owned(), pid);
        spawn_mock_container_monitor(Arc::clone(&self.state), id.to_owned(), child);
        Ok(())
    }

    fn resolve_start_dirs(
        &self,
        id: &str,
        service_def: &serde_json::Value,
    ) -> (PathBuf, Option<PathBuf>) {
        let state = self.lock();
        let wd = state
            .container_dirs
            .get(id)
            .cloned()
            .unwrap_or_else(|| self.root.path().to_path_buf());
        let img_ref = service_def
            .get("image")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let lookup = |key: &str| {
            state
                .image_source_dirs
                .get(key)
                .filter(|p| p.exists())
                .or_else(|| state.image_dirs.get(key))
                .cloned()
        };
        let idir = resolve_image_key(&state, img_ref)
            .and_then(|k| lookup(&k))
            .or_else(|| lookup(img_ref));
        (wd, idir)
    }

    fn mark_container_running(&self, id: &str) {
        let mut state = self.lock();
        if let Some(bytes) = state.containers.get_mut(id) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["State"]["Status"] = serde_json::json!("running");
                val["State"]["Running"] = serde_json::json!(true);
                val["State"]["StartedAt"] = serde_json::json!(now_rfc3339());
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
    }

    fn compose_setup_start_mounts(
        &self,
        workdir: &Path,
        project: &str,
        service_def: &serde_json::Value,
        doc: &serde_json::Value,
    ) -> Vec<String> {
        let top_volumes = doc.get("volumes").and_then(serde_json::Value::as_object);
        let mut mounted_targets = Vec::new();
        let Some(vols) = service_def
            .get("volumes")
            .and_then(serde_json::Value::as_array)
        else {
            return mounted_targets;
        };
        for entry in vols {
            let Some((src, dst)) =
                resolve_start_mount_entry(self.root.path(), project, top_volumes, entry)
            else {
                continue;
            };
            if dst != "/job" && dst != "/work" && dst != "/run" {
                mounted_targets.push(dst.to_owned());
            }
            link_start_mount(workdir, &src, dst);
        }
        mounted_targets
    }

    fn compose_down(&self, subcommand: &str, project: &str, args: &[String]) -> Output {
        let mut state = self.lock();
        let to_remove: Vec<String> = state
            .containers
            .iter()
            .filter_map(|(id, bytes)| {
                let val = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
                let proj = val
                    .pointer("/Config/Labels/com.docker.compose.project")
                    .and_then(serde_json::Value::as_str)?;
                (proj == project).then(|| id.clone())
            })
            .collect();
        for id in to_remove {
            if let Some(pid) = state.container_pids.remove(&id) {
                let _ = Command::new("kill")
                    .args(["-9", &pid.to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            state.containers.remove(&id);
            state.exit_codes.remove(&id);
            state.container_dirs.remove(&id);
        }
        if subcommand == "down" {
            remove_labeled_entries(&mut state.networks, project);
            if args.iter().any(|a| a == "--volumes" || a == "-v") {
                remove_labeled_entries(&mut state.volumes, project);
            }
        }
        ok_output(Vec::new())
    }

    fn compose_ps(&self, project: &str) -> Output {
        let state = self.lock();
        let mut lines = Vec::new();
        for (id, bytes) in &state.containers {
            if let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                let proj = val
                    .pointer("/Config/Labels/com.docker.compose.project")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                if proj == project {
                    lines.push(id.clone());
                }
            }
        }
        ok_output(lines.join("\n").into_bytes())
    }
}

fn remove_labeled_entries(map: &mut BTreeMap<String, serde_json::Value>, project: &str) {
    let keys: Vec<String> = map
        .iter()
        .filter_map(|(k, val)| {
            let proj = val
                .pointer("/Labels/com.docker.compose.project")
                .and_then(serde_json::Value::as_str)?;
            (proj == project).then(|| k.clone())
        })
        .collect();
    for k in keys {
        map.remove(&k);
    }
}

fn compose_env_map(
    files: &[PathBuf],
    envs: &[(String, String)],
    project: &str,
) -> BTreeMap<String, String> {
    let mut env_map = BTreeMap::new();
    if let Some(env_file) = files
        .first()
        .and_then(|f| f.parent())
        .map(|p| p.join(".env"))
        .filter(|p| p.is_file())
    {
        if let Ok(text) = fs::read_to_string(env_file) {
            for line in text.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = trimmed.split_once('=') {
                    env_map.insert(k.trim().to_owned(), v.trim().to_owned());
                }
            }
        }
    }
    for (k, v) in envs {
        env_map.insert(k.clone(), v.clone());
    }
    if !project.is_empty() {
        env_map
            .entry("COMPOSE_PROJECT_NAME".to_owned())
            .or_insert_with(|| project.to_owned());
    }
    env_map
}

fn compose_config(
    project: &str,
    files: &[PathBuf],
    env_map: &BTreeMap<String, String>,
) -> io::Result<Output> {
    let mut doc = match parse_compose_files(files, env_map) {
        Ok(doc) => doc,
        Err(err) => return Ok(err_output(format!("{err}\n"))),
    };
    doc["name"] = serde_json::json!(project);
    if let Some(services) = doc
        .get_mut("services")
        .and_then(serde_json::Value::as_object_mut)
    {
        let base_dir = files
            .first()
            .and_then(|f| f.parent())
            .unwrap_or_else(|| Path::new("."));
        for service in services.values_mut() {
            normalize_compose_service_build(service, base_dir);
            normalize_compose_service_volumes(service, base_dir);
        }
    }
    let json = serde_json::to_vec(&doc).map_err(io::Error::other)?;
    Ok(ok_output(json))
}

fn normalize_compose_service_build(service: &mut serde_json::Value, base_dir: &Path) {
    let Some(build) = service.get_mut("build") else {
        return;
    };
    if let Some(ctx) = build.as_str() {
        let resolved = base_dir.join(ctx);
        *build = serde_json::json!({
            "context": resolved.to_string_lossy(),
            "dockerfile": "Dockerfile",
        });
    } else if let Some(obj) = build.as_object_mut() {
        if let Some(ctx) = obj
            .get("context")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
        {
            obj.insert(
                "context".to_owned(),
                serde_json::json!(base_dir.join(ctx).to_string_lossy()),
            );
        }
        obj.entry("dockerfile")
            .or_insert_with(|| serde_json::json!("Dockerfile"));
    }
}

fn normalize_compose_service_volumes(service: &mut serde_json::Value, base_dir: &Path) {
    let Some(volumes) = service
        .get_mut("volumes")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    for entry in volumes.iter_mut() {
        let Some(spec) = entry.as_str() else {
            continue;
        };
        let parts: Vec<&str> = spec.split(':').collect();
        let (source, target) = match parts.as_slice() {
            [src, dst, ..] => (*src, *dst),
            [dst] => ("", *dst),
            _ => ("", ""),
        };
        let kind = if source.starts_with('/') || source.starts_with('.') {
            "bind"
        } else {
            "volume"
        };
        let resolved_source = if source.starts_with('.') {
            let joined = base_dir.join(source);
            fs::canonicalize(&joined)
                .unwrap_or(joined)
                .to_string_lossy()
                .into_owned()
        } else {
            source.to_owned()
        };
        *entry = serde_json::json!({
            "type": kind,
            "source": resolved_source,
            "target": target,
        });
    }
}

fn compose_pull(files: &[PathBuf], env_map: &BTreeMap<String, String>) -> io::Result<Output> {
    let doc = parse_compose_files(files, env_map)?;
    if let Some(services) = doc.get("services").and_then(serde_json::Value::as_object) {
        for service_def in services.values() {
            let image = service_def
                .get("image")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if image.starts_with("invalid.invalid/") || image.starts_with("missing.invalid/") {
                return Ok(err_output(format!(
                    "pull access denied for {image}: repository does not exist\n"
                )));
            }
        }
    }
    Ok(ok_output(Vec::new()))
}

fn merge_yaml_labels(
    val: Option<&serde_json::Value>,
    out: &mut serde_json::Map<String, serde_json::Value>,
) {
    match val {
        Some(serde_json::Value::Object(map)) => {
            for (k, v) in map {
                out.insert(k.clone(), v.clone());
            }
        }
        Some(serde_json::Value::Array(arr)) => {
            for item in arr {
                if let Some((k, v)) = item.as_str().and_then(|s| s.split_once('=')) {
                    out.insert(k.to_owned(), serde_json::Value::String(v.to_owned()));
                }
            }
        }
        _ => {}
    }
}

fn compose_build_service_image(
    state: &mut MockEngineState,
    service_def: &serde_json::Value,
    labels: &serde_json::Map<String, serde_json::Value>,
    image: &str,
    files: &[PathBuf],
) {
    state.next_seq += 1;
    let built_id = synthetic_digest(&format!("compose-build-{image}-{}", state.next_seq));
    let mut img_labels = serde_json::Map::new();
    for (k, v) in labels {
        if k.starts_with("wrq.") {
            img_labels.insert(k.clone(), v.clone());
        }
    }
    img_labels.insert(
        "wrq.managed".to_owned(),
        serde_json::Value::String("true".to_owned()),
    );
    merge_yaml_labels(service_def.pointer("/build/labels"), &mut img_labels);
    let repo_tag = if image.contains(':') {
        image.to_owned()
    } else {
        format!("{image}:latest")
    };
    let parent_id = compose_from_parent_image(state, service_def, files);
    let img_val = serde_json::json!({
        "Id": built_id,
        "Parent": parent_id,
        "RepoTags": [repo_tag],
        "RepoDigests": [],
        "Created": "2026-01-01T00:00:00Z",
        "Size": 1024_u64,
        "Config": { "Labels": img_labels },
        "Labels": img_labels,
    });
    state.images.insert(built_id, img_val);
}

fn compose_from_parent_image(
    state: &mut MockEngineState,
    service_def: &serde_json::Value,
    files: &[PathBuf],
) -> String {
    let Some(text) = service_def.get("build").and_then(|b| {
        let ctx = b
            .as_str()
            .or_else(|| b.get("context").and_then(serde_json::Value::as_str))
            .unwrap_or(".");
        let df_name = b
            .get("dockerfile")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Dockerfile");
        let base = files
            .first()
            .and_then(|f| f.parent())
            .unwrap_or_else(|| Path::new("."));
        fs::read_to_string(base.join(ctx).join(df_name)).ok()
    }) else {
        return String::new();
    };
    text.lines()
        .find_map(|line| {
            let trimmed = line.trim();
            let rest = trimmed
                .strip_prefix("FROM ")
                .or_else(|| trimmed.strip_prefix("from "))?;
            let base_ref = rest.split_whitespace().next()?;
            if let Some(existing) = resolve_image_key(state, base_ref) {
                return Some(existing);
            }
            let base_id = synthetic_digest(&format!("base:{base_ref}"));
            let base_tag = if base_ref.contains(':') {
                base_ref.to_owned()
            } else {
                format!("{base_ref}:latest")
            };
            state.images.insert(
                base_id.clone(),
                serde_json::json!({
                    "Id": base_id,
                    "Parent": "",
                    "RepoTags": [base_tag],
                    "RepoDigests": [],
                    "Created": "2026-01-01T00:00:00Z",
                    "Size": 1024_u64,
                    "Config": { "Labels": {} },
                    "Labels": {},
                }),
            );
            Some(base_id)
        })
        .unwrap_or_default()
}

fn compose_validate_service(
    state: &MockEngineState,
    service_def: &serde_json::Value,
    doc: &serde_json::Value,
    image: &str,
) -> Result<(), String> {
    if image.contains(".invalid/") {
        let pull_policy = service_def
            .get("pull_policy")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let local_exists = resolve_image_key(state, image).is_some();
        if pull_policy == "never" && !local_exists {
            return Err(format!(
                "image {image} not found locally and pull_policy is never\n"
            ));
        }
        if pull_policy == "always" || !local_exists {
            return Err(format!(
                "pull access denied for {image}: repository does not exist\n"
            ));
        }
    }
    validate_compose_image_mounts(service_def)?;
    validate_compose_external_volumes(state, doc)?;
    validate_compose_external_networks(state, doc)
}

fn validate_compose_image_mounts(service_def: &serde_json::Value) -> Result<(), String> {
    let Some(vols) = service_def
        .get("volumes")
        .and_then(serde_json::Value::as_array)
    else {
        return Ok(());
    };
    for entry in vols {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        if obj.get("type").and_then(serde_json::Value::as_str) == Some("image") {
            let src = obj
                .get("source")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if src.starts_with("missing.invalid/") || src.starts_with("invalid.invalid/") {
                return Err(format!("image mount {src} not found\n"));
            }
        }
    }
    Ok(())
}

fn validate_compose_external_volumes(
    state: &MockEngineState,
    doc: &serde_json::Value,
) -> Result<(), String> {
    let Some(top_vols) = doc.get("volumes").and_then(serde_json::Value::as_object) else {
        return Ok(());
    };
    for (vkey, vdef) in top_vols {
        let is_ext = vdef
            .get("external")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if is_ext {
            let vname = vdef
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(vkey);
            if !state.volumes.contains_key(vname) {
                return Err(format!("external volume {vname} not found\n"));
            }
        }
    }
    Ok(())
}

fn validate_compose_external_networks(
    state: &MockEngineState,
    doc: &serde_json::Value,
) -> Result<(), String> {
    let Some(top_nets) = doc.get("networks").and_then(serde_json::Value::as_object) else {
        return Ok(());
    };
    for (nkey, ndef) in top_nets {
        let is_ext = ndef
            .get("external")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        if is_ext {
            let nname = ndef
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(nkey);
            let exists = state
                .networks
                .values()
                .any(|n| n.get("Name").and_then(serde_json::Value::as_str) == Some(nname));
            if !exists {
                return Err(format!("external network {nname} not found\n"));
            }
        }
    }
    Ok(())
}

fn resolve_top_volume_name(
    project: &str,
    top_volumes: Option<&serde_json::Map<String, serde_json::Value>>,
    key: &str,
) -> String {
    top_volumes
        .and_then(|tv| tv.get(key))
        .and_then(|v| v.get("name"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{project}_{key}"))
}
