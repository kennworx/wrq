impl ContainerEngine for MockEngine {
    fn wait_container(&self, id: &str) -> EngineFuture<i64> {
        let mut state = self.lock();
        state.calls.push(format!("wait {id}"));
        let resolved = resolve_container_id(&state, id).unwrap_or_else(|| id.to_owned());
        let override_resp = state.wait_overrides.get(&resolved).cloned();
        let exit_code = state.exit_codes.get(&resolved).copied();
        let state_arc = Arc::clone(&self.state);
        drop(state);

        Box::pin(async move {
            if let Some((delay, code)) = override_resp {
                tokio::time::sleep(delay).await;
                if let Some(c) = code {
                    return Ok(c);
                }
                return Err(io::Error::other(format!("wait failed for {resolved}")));
            }
            if let Some(code) = exit_code {
                return Ok(code);
            }
            // Poll while container is running in background.
            for _ in 0..2000 {
                {
                    let guard = state_arc
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if let Some(code) = guard.exit_codes.get(&resolved).copied() {
                        return Ok(code);
                    }
                    if !guard.containers.contains_key(&resolved) {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            format!("no such container: {resolved}"),
                        ));
                    }
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("timed out waiting for {resolved}"),
            ))
        })
    }

    fn inspect_container(&self, id: &str, _bound: Duration) -> io::Result<Option<Vec<u8>>> {
        self.run_hook(&format!("inspect {id}"))?;
        let mut state = self.lock();
        state.calls.push(format!("inspect {id}"));
        if let Some(mode) = state.inspect_override.clone() {
            match mode {
                InspectOverride::Error(msg) => return Err(io::Error::other(msg)),
                InspectOverride::Raw(bytes) => return Ok(Some(bytes)),
                InspectOverride::RemoveAndMiss => {
                    if let Some(resolved) = resolve_container_id(&state, id) {
                        state.containers.remove(&resolved);
                        state.exit_codes.remove(&resolved);
                        state.container_dirs.remove(&resolved);
                    }
                    return Ok(None);
                }
            }
        }
        let Some(resolved) = resolve_container_id(&state, id) else {
            return Ok(None);
        };
        if state.corrupt_inspect.contains(&resolved) {
            return Ok(Some(b"{not-json".to_vec()));
        }
        Ok(state.containers.get(&resolved).cloned())
    }

    fn list_containers(&self, all: bool, _bound: Duration) -> io::Result<Vec<serde_json::Value>> {
        self.run_hook(&format!("list_containers all={all}"))?;
        let mut state = self.lock();
        state.calls.push(format!("list_containers all={all}"));
        let mut out = Vec::new();
        for bytes in state.containers.values() {
            if let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                let running = val
                    .pointer("/State/Running")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                if all || running {
                    out.push(val);
                }
            }
        }
        Ok(out)
    }

    fn remove_container(
        &self,
        id: &str,
        force: bool,
        volumes: bool,
        _bound: Duration,
    ) -> io::Result<bool> {
        self.run_hook(&format!("remove_container {id}"))?;
        let mut state = self.lock();
        state
            .calls
            .push(format!("remove_container {id} force={force} v={volumes}"));
        let Some(resolved) = resolve_container_id(&state, id) else {
            return Ok(false);
        };
        if let Some(pid) = state.container_pids.remove(&resolved) {
            let _ = Command::new("kill")
                .args(["-9", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        state.exit_codes.remove(&resolved);
        state.container_dirs.remove(&resolved);
        Ok(state.containers.remove(&resolved).is_some())
    }

    fn update_cpuset(&self, id: &str, cpuset: &str, _bound: Duration) -> io::Result<()> {
        self.run_hook(&format!("update_cpuset {id} {cpuset}"))?;
        let mut state = self.lock();
        state
            .calls
            .push(format!("update --cpuset-cpus {cpuset} {id}"));
        let Some(resolved) = resolve_container_id(&state, id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("No such container: {id}"),
            ));
        };
        if let Some(bytes) = state.containers.get_mut(&resolved) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                let exited = val
                    .pointer("/State/Status")
                    .and_then(serde_json::Value::as_str)
                    == Some("exited");
                if exited {
                    return Err(io::Error::other(format!(
                        "Cannot update container {id}: container is not running"
                    )));
                }
                val["HostConfig"]["CpusetCpus"] = serde_json::json!(cpuset);
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
        Ok(())
    }

    fn update_resources(
        &self,
        id: &str,
        cpuset: &str,
        nano_cpus: u64,
        _bound: Duration,
    ) -> io::Result<()> {
        self.run_hook(&format!("update_resources {id} {cpuset}"))?;
        let mut state = self.lock();
        state.calls.push(format!(
            "update --cpuset-cpus {cpuset} --cpus {} {id}",
            nano_cpus / 1_000_000_000
        ));
        let Some(resolved) = resolve_container_id(&state, id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("No such container: {id}"),
            ));
        };
        if let Some(bytes) = state.containers.get_mut(&resolved) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["HostConfig"]["CpusetCpus"] = serde_json::json!(cpuset);
                val["HostConfig"]["NanoCpus"] = serde_json::json!(nano_cpus);
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
        Ok(())
    }

    fn pause_container(&self, id: &str, _bound: Duration) -> io::Result<()> {
        let mut state = self.lock();
        state.calls.push(format!("pause {id}"));
        let Some(resolved) = resolve_container_id(&state, id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("No such container: {id}"),
            ));
        };
        if state.exit_on_pause.contains(&resolved) {
            if let Some(bytes) = state.containers.get_mut(&resolved) {
                if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                    val["State"]["Running"] = serde_json::json!(false);
                    val["State"]["Paused"] = serde_json::json!(false);
                    val["State"]["Status"] = serde_json::json!("exited");
                    if let Ok(updated) = serde_json::to_vec(&val) {
                        *bytes = updated;
                    }
                }
            }
            return Err(io::Error::other(format!(
                "container {resolved} is not running"
            )));
        }
        if state.fail_pause.contains(&resolved)
            || std::env::var("FAKE_DOCKER_FAIL_PAUSE")
                .is_ok_and(|target| !target.is_empty() && (target == resolved || target == id))
        {
            return Err(io::Error::other(format!(
                "simulated pause failure for {resolved}"
            )));
        }
        if let Some(bytes) = state.containers.get_mut(&resolved) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["State"]["Paused"] = serde_json::json!(true);
                val["State"]["Status"] = serde_json::json!("paused");
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
        if state.fail_after_pause.contains(&resolved) {
            return Err(io::Error::other(format!(
                "simulated failure after pause for {resolved}"
            )));
        }
        Ok(())
    }

    fn unpause_container(&self, id: &str, _bound: Duration) -> io::Result<()> {
        self.run_hook(&format!("unpause {id}"))?;
        let mut state = self.lock();
        state.calls.push(format!("unpause {id}"));
        let Some(resolved) = resolve_container_id(&state, id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("No such container: {id}"),
            ));
        };
        if state.fail_unpause.contains(&resolved) {
            return Err(io::Error::other(format!(
                "simulated unpause failure for {resolved}"
            )));
        }
        if let Some(bytes) = state.containers.get_mut(&resolved) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["State"]["Paused"] = serde_json::json!(false);
                val["State"]["Status"] = serde_json::json!("running");
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
        Ok(())
    }

    fn stop_container(
        &self,
        id: &str,
        timeout_secs: Option<u64>,
        _bound: Duration,
    ) -> io::Result<()> {
        self.run_hook(&format!("stop {id}"))?;
        let mut state = self.lock();
        match timeout_secs {
            Some(secs) => state.calls.push(format!("stop -t {secs} {id}")),
            None => state.calls.push(format!("stop {id}")),
        }
        if let Some(resolved) = resolve_container_id(&state, id) {
            let ignore_stop = std::env::var_os("FAKE_DOCKER_IGNORE_STOP").is_some();
            if let Some(pid) = state.container_pids.remove(&resolved) {
                let sig = if ignore_stop { "-9" } else { "-TERM" };
                let _ = Command::new("kill")
                    .args([sig, &pid.to_string()])
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status();
            }
            let stop_code = if ignore_stop { 137 } else { 143 };
            let finished_offset = state.stop_finished_offset_ms;
            if let Some(bytes) = state.containers.get_mut(&resolved) {
                if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                    val["State"]["Running"] = serde_json::json!(false);
                    val["State"]["Status"] = serde_json::json!("exited");
                    val["State"]["ExitCode"] = serde_json::json!(stop_code);
                    if let Some(offset_ms) = finished_offset {
                        let base_ms = i64::try_from(crate::clock::now_ms()).unwrap_or(i64::MAX);
                        let now_ms = base_ms.saturating_add(offset_ms);
                        if let Some(dt) = chrono::DateTime::from_timestamp_millis(now_ms) {
                            val["State"]["FinishedAt"] = serde_json::json!(dt.to_rfc3339());
                        }
                    }
                    if let Ok(updated) = serde_json::to_vec(&val) {
                        *bytes = updated;
                    }
                }
            }
            state.exit_codes.insert(resolved, stop_code);
        }
        Ok(())
    }

    fn dangling_image_ids(&self, _bound: Duration) -> io::Result<Vec<String>> {
        let mut state = self.lock();
        state.calls.push("images dangling".to_owned());
        let parents: BTreeSet<&str> = state
            .images
            .values()
            .filter_map(|img| img.get("Parent").and_then(serde_json::Value::as_str))
            .filter(|p| !p.is_empty())
            .collect();
        let mut out: BTreeSet<String> = state.dangling_images.clone();
        for img in state.images.values() {
            let no_tags = img
                .get("RepoTags")
                .and_then(serde_json::Value::as_array)
                .is_none_or(Vec::is_empty);
            let no_digests = img
                .get("RepoDigests")
                .and_then(serde_json::Value::as_array)
                .is_none_or(Vec::is_empty);
            if no_tags && no_digests {
                if let Some(id) = img.get("Id").and_then(serde_json::Value::as_str) {
                    if !parents.contains(id) {
                        out.insert(id.to_owned());
                    }
                }
            }
        }
        Ok(out.into_iter().collect())
    }

    fn list_images(&self, _bound: Duration) -> io::Result<Vec<serde_json::Value>> {
        self.run_hook("list_images")?;
        let mut state = self.lock();
        state.calls.push("list_images".to_owned());
        Ok(state.images.values().cloned().collect())
    }

    fn inspect_image(
        &self,
        reference: &str,
        _bound: Duration,
    ) -> io::Result<Option<serde_json::Value>> {
        self.run_hook(&format!("inspect_image {reference}"))?;
        let mut state = self.lock();
        let call = format!("inspect_image {reference}");
        state.calls.push(call.clone());
        if let Some(remaining) = state.timeout_ops.get_mut(&call) {
            if *remaining > 0 {
                *remaining -= 1;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "still running after 300ms",
                ));
            }
        }
        let lookup = reference
            .strip_prefix("docker.io/library/")
            .unwrap_or(reference);
        if let Some(found) = state
            .images
            .get(reference)
            .or_else(|| state.images.get(lookup))
        {
            return Ok(Some(found.clone()));
        }
        Ok(state
            .images
            .values()
            .find(|img| {
                img.get("Id").and_then(serde_json::Value::as_str) == Some(reference)
                    || img
                        .get("RepoTags")
                        .and_then(serde_json::Value::as_array)
                        .is_some_and(|tags| {
                            tags.iter().any(|t| {
                                t.as_str() == Some(reference) || t.as_str() == Some(lookup)
                            })
                        })
            })
            .cloned())
    }

    fn delete_image(&self, id: &str, _bound: Duration) -> io::Result<bool> {
        self.run_hook(&format!("delete_image {id}"))?;
        let mut state = self.lock();
        state.calls.push(format!("delete_image {id}"));
        let removed_dangling = state.dangling_images.remove(id);
        let mut removed_image = false;
        // If `id` is a tag on an image that also has other tags, untag it without deleting the image.
        for img in state.images.values_mut() {
            if let Some(tags) = img
                .get_mut("RepoTags")
                .and_then(serde_json::Value::as_array_mut)
            {
                if tags.len() > 1 && tags.iter().any(|t| t.as_str() == Some(id)) {
                    tags.retain(|t| t.as_str() != Some(id));
                    return Ok(true);
                }
            }
        }
        // Deleting by image ID when referenced in multiple distinct repositories fails (matches Docker/Podman).
        let multi_tag_by_id = state.images.values().any(|img| {
            img.get("Id").and_then(serde_json::Value::as_str) == Some(id)
                && img
                    .get("RepoTags")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|tags| {
                        let repos: BTreeSet<&str> = tags
                            .iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(|t| t.split(':').next().unwrap_or(t))
                            .collect();
                        repos.len() > 1
                    })
        });
        if multi_tag_by_id {
            return Err(io::Error::other(format!(
                "unable to delete {id}: image is referenced in multiple repositories"
            )));
        }
        // Deleting an image that has dependent child images fails (matches Docker/Podman).
        let has_children = state.images.values().any(|img| {
            img.get("Parent").and_then(serde_json::Value::as_str) == Some(id)
                && img.get("Id").and_then(serde_json::Value::as_str) != Some(id)
        });
        if has_children {
            return Err(io::Error::other(format!(
                "unable to delete {id}: image has dependent child images"
            )));
        }
        if state.images.remove(id).is_some() {
            removed_image = true;
        }
        if !removed_image {
            let matching_key = state.images.iter().find_map(|(k, img)| {
                let by_id = img.get("Id").and_then(serde_json::Value::as_str) == Some(id);
                let by_tag = img
                    .get("RepoTags")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some(id)));
                (by_id || by_tag).then(|| k.clone())
            });
            if let Some(key) = matching_key {
                state.images.remove(&key);
                removed_image = true;
            }
        }
        Ok(removed_dangling || removed_image)
    }

    fn tag_image(&self, source: &str, target: &str, _bound: Duration) -> io::Result<()> {
        let mut state = self.lock();
        state.calls.push(format!("tag {source} {target}"));
        if state.fail_tag {
            return Err(io::Error::other("tag refused"));
        }
        // Remove `target` from any other image first (Docker moves tags).
        for img in state.images.values_mut() {
            if let Some(tags) = img
                .get_mut("RepoTags")
                .and_then(serde_json::Value::as_array_mut)
            {
                tags.retain(|t| t.as_str() != Some(target));
            }
        }
        let matching_key = state.images.iter().find_map(|(k, img)| {
            let by_key = k == source;
            let by_id = img.get("Id").and_then(serde_json::Value::as_str) == Some(source);
            let by_tag = img
                .get("RepoTags")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some(source)));
            (by_key || by_id || by_tag).then(|| k.clone())
        });
        let Some(key) = matching_key else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("No such image: {source}"),
            ));
        };
        if let Some(img) = state.images.get_mut(&key) {
            let tags = img["RepoTags"].as_array_mut().unwrap();
            if !tags.iter().any(|t| t.as_str() == Some(target)) {
                tags.push(serde_json::Value::String(target.to_owned()));
            }
        }
        Ok(())
    }

    fn prune_dangling_images(&self, until: &str, _bound: Duration) -> io::Result<()> {
        let mut state = self.lock();
        state
            .calls
            .push(format!("image prune --force --filter until={until}"));
        state.dangling_images.clear();
        Ok(())
    }

    fn create_volume(
        &self,
        name: &str,
        labels: &BTreeMap<String, String>,
        _bound: Duration,
    ) -> io::Result<serde_json::Value> {
        let call = format!("volume create {name}");
        self.run_hook(&call)?;
        if name.is_empty() || name.contains('/') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("volume create {name}: invalid volume name"),
            ));
        }
        let mut state = self.lock();
        state.calls.push(call.clone());
        if let Some(remaining) = state.timeout_ops.get_mut(&call) {
            if *remaining > 0 {
                *remaining -= 1;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "still running after 300ms",
                ));
            }
        }
        // Docker volume create is idempotent: an existing volume keeps its original labels.
        if let Some(existing) = state.volumes.get(name) {
            return Ok(existing.clone());
        }
        let mountpoint = self.root.path().join("volumes").join(name);
        let _ = fs::create_dir_all(&mountpoint);
        let entry = serde_json::json!({
            "Name": name,
            "Labels": labels,
            "Mountpoint": mountpoint.to_string_lossy(),
            "CreatedAt": "2026-01-01T00:00:00Z",
        });
        state.volumes.insert(name.to_owned(), entry.clone());
        Ok(entry)
    }

    fn inspect_volume(
        &self,
        name: &str,
        _bound: Duration,
    ) -> io::Result<Option<serde_json::Value>> {
        let mut state = self.lock();
        let call = format!("volume inspect {name}");
        state.calls.push(call.clone());
        if let Some(remaining) = state.timeout_ops.get_mut(&call) {
            if *remaining > 0 {
                *remaining -= 1;
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "still running after 300ms",
                ));
            }
        }
        Ok(state.volumes.get(name).cloned())
    }

    fn list_volumes(&self, _bound: Duration) -> io::Result<Vec<serde_json::Value>> {
        self.run_hook("list_volumes")?;
        let mut state = self.lock();
        state.calls.push("list_volumes".to_owned());
        Ok(state.volumes.values().cloned().collect())
    }

    fn remove_volume(&self, name: &str, force: bool, _bound: Duration) -> io::Result<bool> {
        self.run_hook(&format!("remove_volume {name}"))?;
        let mut state = self.lock();
        state
            .calls
            .push(format!("remove_volume {name} force={force}"));
        Ok(state.volumes.remove(name).is_some())
    }

    fn list_networks(&self, _bound: Duration) -> io::Result<Vec<serde_json::Value>> {
        self.run_hook("list_networks")?;
        let mut state = self.lock();
        state.calls.push("list_networks".to_owned());
        Ok(state.networks.values().cloned().collect())
    }

    fn remove_network(&self, id: &str, _bound: Duration) -> io::Result<bool> {
        let mut state = self.lock();
        state.calls.push(format!("network rm {id}"));
        Ok(state.networks.remove(id).is_some())
    }

    fn daemon_info(&self, _bound: Duration) -> io::Result<serde_json::Value> {
        let mut state = self.lock();
        state.calls.push("daemon_info".to_owned());
        Ok(state.info.clone().unwrap_or_else(|| {
            serde_json::json!({
                "OSType": "linux",
                "Architecture": "x86_64",
                "NCPU": 8,
                "DockerRootDir": self.root.path().to_string_lossy(),
            })
        }))
    }

    fn container_logs(
        &self,
        id: &str,
        stream_param: &str,
        _since_secs: Option<u64>,
        _bound: Duration,
    ) -> io::Result<(u16, Vec<u8>)> {
        self.run_hook(&format!("logs {id} {stream_param}"))?;
        let mut state = self.lock();
        state.calls.push(format!("logs {id} {stream_param}"));
        let Some(resolved) = resolve_container_id(&state, id) else {
            return Ok((404, b"no such container".to_vec()));
        };
        let stream_num =
            u8::from(stream_param == "stdout") + if stream_param == "stderr" { 2 } else { 0 };
        if let Some((status, remaining)) =
            state.log_failures.get_mut(&(resolved.clone(), stream_num))
        {
            if *remaining > 0 {
                let code = *status;
                *remaining -= 1;
                return Ok((code, format!("simulated log failure {code}").into_bytes()));
            }
        }
        let body = state
            .logs
            .get(&(resolved, stream_param.to_owned()))
            .cloned()
            .unwrap_or_default();
        Ok((200, body))
    }

    fn copy_from_container(
        &self,
        container: &str,
        path: &str,
        bound: Duration,
    ) -> io::Result<Vec<u8>> {
        self.engine_copy_from_container(container, path, bound)
    }

    fn copy_to_container(
        &self,
        container: &str,
        path: &str,
        tar: &[u8],
        _bound: Duration,
    ) -> io::Result<()> {
        self.run_hook(&format!("cp -> {container}:{path}"))?;
        let mut state = self.lock();
        state.calls.push(format!("cp -> {container}:{path}"));
        let resolved = resolve_container_id(&state, container).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!("No such container: {container}"),
            )
        })?;
        let root_dir = state
            .container_dirs
            .get(&resolved)
            .cloned()
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("No such container: {container}"),
                )
            })?;
        drop(state);
        let dest = root_dir.join(path.trim_start_matches('/'));
        fs::create_dir_all(&dest)?;
        let mut archive = tar::Archive::new(io::Cursor::new(tar));
        archive.unpack(&dest)?;
        Ok(())
    }

    fn copy_host_path_to_container(
        &self,
        container: &str,
        src: &str,
        dest_path: &str,
        _bound: Duration,
    ) -> io::Result<()> {
        self.copy_host_path_inner(container, src, dest_path)
    }

    fn compose(
        &self,
        args: &[String],
        envs: &[(String, String)],
        _bound: Duration,
    ) -> io::Result<Output> {
        let call = if args.first().map(String::as_str) == Some("compose") {
            args.join(" ")
        } else {
            format!("compose {}", args.join(" "))
        };
        self.run_hook(&call)?;
        let compose_hook = self.lock().compose_hook.clone();
        if let Some(hook) = compose_hook {
            if let Some(res) = hook(self, args) {
                return res;
            }
        }
        self.lock().calls.push(call);
        let (project, files, rest) = extract_compose_flags(args);
        let env_map = compose_env_map(&files, envs, &project);
        let subcommand = rest.first().map(String::as_str).unwrap_or_default();

        match subcommand {
            "config" => compose_config(&project, &files, &env_map),
            "pull" => compose_pull(&files, &env_map),
            "create" | "up" | "start" => {
                self.compose_run(subcommand, &project, &files, args, envs, &env_map)
            }
            "down" | "rm" => Ok(self.compose_down(subcommand, &project, args)),
            "ps" => Ok(self.compose_ps(&project)),
            other => Ok(err_output(format!(
                "unsupported mock compose subcommand: {other}"
            ))),
        }
    }

    fn build_image_streaming(
        &self,
        args: &[String],
        envs: &[(String, String)],
        bound: Duration,
        on_line: &mut dyn FnMut(&str),
    ) -> io::Result<Output> {
        let hook = self.lock().build_stream_hook.clone();
        if let Some(hook) = hook {
            if let Some(res) = hook(self, args, on_line) {
                return res;
            }
        }
        self.build_image(args, envs, bound)
    }

    fn build_image(
        &self,
        args: &[String],
        _envs: &[(String, String)],
        _bound: Duration,
    ) -> io::Result<Output> {
        self.engine_build_image(args, _envs, _bound)
    }

    fn container_diff(&self, id: &str, _bound: Duration) -> io::Result<Vec<u8>> {
        self.engine_container_diff(id, _bound)
    }

    fn create_container(&self, args: &[String], _bound: Duration) -> io::Result<Output> {
        self.engine_create_container(args, _bound)
    }

    fn start_attach(&self, id: &str, _bound: Duration) -> io::Result<Output> {
        self.engine_start_attach(id, _bound)
    }
}
