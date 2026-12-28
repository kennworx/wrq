impl MockEngine {
    /// Executes a Docker-CLI-shaped command directly against this in-process [`MockEngine`]
    /// for concise test setup and assertions without spawning any subprocesses.
    pub fn docker(&self, args: &[&str]) -> MockReply {
        let bound = Duration::from_secs(5);
        if let Some(reply) = self.docker_container_cmd(args, bound) {
            return reply;
        }
        if let Some(reply) = self.docker_image_cmd(args, bound) {
            return reply;
        }
        if let Some(reply) = self.docker_volume_cmd(args, bound) {
            return reply;
        }
        if let Some(reply) = self.docker_network_cmd(args, bound) {
            return reply;
        }
        if let Some(reply) = self.docker_misc_cmd(args, bound) {
            return reply;
        }
        MockReply::err(format!(
            "unsupported mock docker command: {}\n",
            args.join(" ")
        ))
    }

    fn docker_container_cmd(&self, args: &[&str], bound: Duration) -> Option<MockReply> {
        Some(match args {
            ["create", rest @ ..] => self.docker_create(rest),
            ["rm", rest @ ..] | ["container", "rm", rest @ ..] => {
                for id in rest.iter().copied().filter(|a| !a.starts_with('-')) {
                    let _ = self.remove_container(id, true, false, bound);
                }
                MockReply::ok(Vec::new())
            }
            ["container", "ls", rest @ ..] => self.docker_container_ls(rest),
            ["inspect", "--format", fmt, id] | ["container", "inspect", "--format", fmt, id] => {
                self.docker_inspect_formatted(fmt, id, bound)
            }
            ["inspect", rest @ ..] | ["container", "inspect", rest @ ..] => {
                self.docker_inspect_containers(rest, bound)
            }
            ["cp", src, dst] => self.docker_cp(src, dst),
            ["kill", rest @ ..] => self.docker_kill(rest),
            ["exec", container, rest @ ..] => self.docker_exec(container, rest),
            ["start", id] => self.docker_start(id),
            ["wait", containers @ ..] => self.docker_wait(containers),
            ["stop", rest @ ..] => self.docker_stop(rest, bound),
            ["ps", rest @ ..] => self.docker_ps(rest),
            ["pause", id] => unit_reply(self.pause_container(id, bound)),
            ["unpause", id] => unit_reply(self.unpause_container(id, bound)),
            ["commit", container] => self.docker_commit(container),
            _ => return None,
        })
    }

    fn docker_image_cmd(&self, args: &[&str], bound: Duration) -> Option<MockReply> {
        Some(match args {
            ["image", "inspect", "--format", "{{.Id}}", rest @ ..] => {
                self.docker_image_inspect_ids(rest, bound)
            }
            ["image", "inspect", rest @ ..] => self.docker_image_inspect_json(rest, bound),
            ["image", "rm", rest @ ..] => {
                for id in rest.iter().copied().filter(|a| !a.starts_with('-')) {
                    let _ = self.delete_image(id, bound);
                }
                MockReply::ok(Vec::new())
            }
            ["image", "ls", rest @ ..] => self.docker_image_ls(rest, bound),
            ["tag", source, target] => unit_reply(self.tag_image(source, target, bound)),
            _ => return None,
        })
    }

    fn docker_volume_cmd(&self, args: &[&str], bound: Duration) -> Option<MockReply> {
        Some(match args {
            ["volume", "create", rest @ ..] => self.docker_volume_create(rest, bound),
            ["volume", "inspect", name] => match self.inspect_volume(name, bound) {
                Ok(Some(val)) => MockReply::ok(serde_json::to_vec(&vec![val]).unwrap_or_default()),
                _ => MockReply::err(format!("no such volume: {name}\n")),
            },
            ["volume", "rm", rest @ ..] => {
                for name in rest.iter().copied().filter(|a| !a.starts_with('-')) {
                    let _ = self.remove_volume(name, true, bound);
                }
                MockReply::ok(Vec::new())
            }
            ["volume", "ls", rest @ ..] => self.docker_volume_ls(rest, bound),
            _ => return None,
        })
    }

    fn docker_network_cmd(&self, args: &[&str], bound: Duration) -> Option<MockReply> {
        Some(match args {
            ["network", "create", rest @ ..] => self.docker_network_create(rest),
            ["network", "inspect", rest @ ..] => self.docker_network_inspect(rest),
            ["network", "rm", rest @ ..] => {
                for id in rest.iter().copied().filter(|a| !a.starts_with('-')) {
                    let _ = self.remove_network(id, bound);
                }
                MockReply::ok(Vec::new())
            }
            ["network", "ls", rest @ ..] => self.docker_network_ls(rest, bound),
            _ => return None,
        })
    }

    fn docker_misc_cmd(&self, args: &[&str], bound: Duration) -> Option<MockReply> {
        Some(match args {
            ["info", "--format", "{{json .}}"] => match self.daemon_info(bound) {
                Ok(val) => MockReply::ok(format!("{val}\n")),
                Err(err) => MockReply::err(format!("{err}\n")),
            },
            ["info", "--format", "{{.DockerRootDir}}"] => match self.daemon_info(bound) {
                Ok(val) => MockReply::ok(
                    format!(
                        "{}\n",
                        val.get("DockerRootDir")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("")
                    )
                    .into_bytes(),
                ),
                Err(err) => MockReply::err(format!("{err}\n")),
            },
            ["update", "--cpuset-cpus", cpuset, id] => {
                unit_reply(self.update_cpuset(id, cpuset, bound))
            }
            ["update", "--cpuset-cpus", cpuset, "--cpus", cpus, id] => {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "test CPU values are small positive numbers"
                )]
                let nano = (cpus.parse::<f64>().unwrap_or(0.0) * 1_000_000_000.0) as u64;
                unit_reply(self.update_resources(id, cpuset, nano, bound))
            }
            ["build", ..] => {
                let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
                output_reply(self.build_image(&owned, &[], bound))
            }
            ["compose", ..] => {
                let owned: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
                output_reply(self.compose(&owned, &[], bound))
            }
            _ => return None,
        })
    }

    fn docker_create(&self, rest: &[&str]) -> MockReply {
        let parsed = parse_create_args(rest);
        let image_ref = parsed.image_ref.as_str();
        let mut state = self.lock();
        state.next_seq += 1;
        let seq = state.next_seq;
        let cname = parsed.name.unwrap_or_else(|| format!("mock-ctr-{seq}"));
        let id = synthetic_digest(&format!("{cname}-{seq}"))
            .trim_start_matches("sha256:")
            .to_owned();
        let image_id = resolve_image_key(&state, image_ref)
            .and_then(|k| {
                state
                    .images
                    .get(&k)
                    .and_then(|img| img.get("Id"))
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| image_ref.to_owned());
        let dir = self.root.path().join("containers").join(&id);
        let _ = fs::create_dir_all(dir.join("job/state"));
        let created_ts = now_rfc3339();
        let inspect = serde_json::json!({
            "Id": id,
            "Name": format!("/{cname}"),
            "Created": created_ts,
            "Image": image_id,
            "Mounts": parsed.mounts,
            "Config": {
                "Image": image_ref,
                "Labels": parsed.labels,
                "WorkingDir": "",
            },
            "HostConfig": {
                "CpusetCpus": "",
                "NanoCpus": 0,
                "RestartPolicy": { "Name": "no", "MaximumRetryCount": 0 },
            },
            "State": {
                "Status": "running",
                "Running": true,
                "Paused": false,
                "OOMKilled": false,
                "ExitCode": 0,
                "Error": "",
                "StartedAt": "2026-01-01T00:00:00Z",
                "FinishedAt": "",
            },
            "NetworkSettings": { "Networks": parsed.networks },
        });
        ensure_mount_volumes(&mut state, &parsed.mounts, &created_ts);
        state
            .containers
            .insert(id.clone(), serde_json::to_vec(&inspect).unwrap());
        state.container_dirs.insert(id.clone(), dir);
        state.exit_codes.insert(id.clone(), 0);
        MockReply::ok(format!("{id}\n"))
    }

    fn docker_container_ls(&self, rest: &[&str]) -> MockReply {
        let all = rest.contains(&"-a") || rest.contains(&"--all");
        let (label_filters, id_filters, format) = parse_container_ls_args(rest);
        let state = self.lock();
        let mut rows = Vec::new();
        for (cid, bytes) in &state.containers {
            let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
                continue;
            };
            let running = val
                .pointer("/State/Running")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            if !all && !running {
                continue;
            }
            if !id_filters.is_empty()
                && !id_filters
                    .iter()
                    .any(|f| cid == f || cid.starts_with(f.as_str()))
            {
                continue;
            }
            let labels = val
                .pointer("/Config/Labels")
                .and_then(serde_json::Value::as_object);
            if !matches_label_filters(labels, &label_filters) {
                continue;
            }
            if format == Some("{{.Names}}") {
                let name = val
                    .get("Name")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(cid.as_str())
                    .trim_start_matches('/');
                rows.push(name.to_owned());
            } else {
                rows.push(cid.clone());
            }
        }
        lines_reply(&rows)
    }

    fn docker_inspect_formatted(&self, fmt: &str, id: &str, bound: Duration) -> MockReply {
        match self.inspect_container(id, bound) {
            Ok(Some(bytes)) => {
                let val: serde_json::Value = serde_json::from_slice(&bytes).unwrap_or_default();
                let out = format_container_inspect(fmt, &val, &bytes);
                MockReply::ok(format!("{out}\n").into_bytes())
            }
            Ok(None) => MockReply::err(format!("No such container: {id}\n")),
            Err(err) => MockReply::err(format!("{err}\n")),
        }
    }

    fn docker_inspect_containers(&self, rest: &[&str], bound: Duration) -> MockReply {
        let mut out = Vec::new();
        for id in rest.iter().copied().filter(|a| !a.starts_with('-')) {
            match self.inspect_container(id, bound) {
                Ok(Some(bytes)) => {
                    if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                        out.push(val);
                    }
                }
                _ => return MockReply::err(format!("No such container: {id}\n")),
            }
        }
        MockReply::ok(serde_json::to_vec(&out).unwrap_or_default())
    }

    fn docker_image_inspect_ids(&self, rest: &[&str], bound: Duration) -> MockReply {
        let mut lines = Vec::new();
        for reference in rest {
            match self.inspect_image(reference, bound) {
                Ok(Some(val)) => {
                    if let Some(id) = val.get("Id").and_then(serde_json::Value::as_str) {
                        lines.push(id.to_owned());
                    }
                }
                _ => return MockReply::err(format!("No such image: {reference}\n")),
            }
        }
        MockReply::ok(format!("{}\n", lines.join("\n")))
    }

    fn docker_image_inspect_json(&self, rest: &[&str], bound: Duration) -> MockReply {
        let mut out = Vec::new();
        for reference in rest.iter().copied().filter(|a| !a.starts_with('-')) {
            match self.inspect_image(reference, bound) {
                Ok(Some(val)) => out.push(val),
                _ => return MockReply::err(format!("No such image: {reference}\n")),
            }
        }
        MockReply::ok(serde_json::to_vec(&out).unwrap_or_default())
    }

    fn docker_image_ls(&self, rest: &[&str], bound: Duration) -> MockReply {
        let mut filter_ref: Option<&str> = None;
        let mut i = 0;
        while i < rest.len() {
            if rest[i] == "--filter" || rest[i] == "--format" {
                i += 2;
            } else if rest[i].starts_with('-') {
                i += 1;
            } else {
                filter_ref = Some(rest[i]);
                i += 1;
            }
        }
        let ids: Vec<String> = self
            .list_images(bound)
            .unwrap_or_default()
            .into_iter()
            .filter(|v| image_matches_ref(v, filter_ref))
            .filter_map(|v| {
                v.get("Id")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        lines_reply(&ids)
    }

    fn container_root_dir(&self, container: &str) -> Result<PathBuf, MockReply> {
        let state = self.lock();
        let Some(cid) = resolve_container_id(&state, container) else {
            return Err(MockReply::err(format!("No such container: {container}\n")));
        };
        state
            .container_dirs
            .get(&cid)
            .cloned()
            .ok_or_else(|| MockReply::err(format!("No root for container: {container}\n")))
    }

    fn docker_cp(&self, src: &str, dst: &str) -> MockReply {
        if let Some((container, rel)) = src.split_once(':') {
            return self.docker_cp_from(container, rel, dst);
        }
        let Some((container, rel)) = dst.split_once(':') else {
            return MockReply::err(format!("unsupported mock cp: {src} -> {dst}\n"));
        };
        self.docker_cp_to(src, container, rel)
    }

    fn docker_cp_from(&self, container: &str, rel: &str, dst: &str) -> MockReply {
        let root = match self.container_root_dir(container) {
            Ok(r) => r,
            Err(reply) => return reply,
        };
        let source = root.join(rel.trim_start_matches('/'));
        if !source.exists() {
            return MockReply::err(format!(
                "Could not find the file {rel} in container {container}\n"
            ));
        }
        copy_file_to_path(&source, dst)
    }

    fn docker_cp_to(&self, src: &str, container: &str, rel: &str) -> MockReply {
        let root = match self.container_root_dir(container) {
            Ok(r) => r,
            Err(reply) => return reply,
        };
        let target = root.join(rel.trim_start_matches('/'));
        let src_path = Path::new(src);
        if src_path.is_dir() {
            return unit_reply(copy_dir_rec(src_path, &target));
        }
        if let Some(parent) = target.parent() {
            let _ = fs::create_dir_all(parent);
        }
        match fs::copy(src_path, &target) {
            Ok(_) => MockReply::ok(Vec::new()),
            Err(err) => MockReply::err(format!("{err}\n")),
        }
    }

    fn docker_kill(&self, rest: &[&str]) -> MockReply {
        let Some(container) = rest.last() else {
            return MockReply::err("missing container id\n");
        };
        let mut state = self.lock();
        let Some(cid) = resolve_container_id(&state, container) else {
            return MockReply::err(format!("No such container: {container}\n"));
        };
        if let Some(pid) = state.container_pids.remove(&cid) {
            let _ = Command::new("kill")
                .args(["-9", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        if let Some(bytes) = state.containers.get_mut(&cid) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["State"]["Status"] = serde_json::json!("exited");
                val["State"]["Running"] = serde_json::json!(false);
                val["State"]["ExitCode"] = serde_json::json!(137);
                val["State"]["FinishedAt"] = serde_json::json!(now_rfc3339());
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
        state.exit_codes.insert(cid, 137);
        MockReply::ok(Vec::new())
    }

    fn docker_exec(&self, container: &str, rest: &[&str]) -> MockReply {
        let (mounts, cdir, ctr_envs) = match self.exec_container_context(container) {
            Ok(ctx) => ctx,
            Err(reply) => return reply,
        };
        if let ["sh", "-c", script] = rest {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", script]).envs(ctr_envs);
            if let Some(dir) = &cdir {
                cmd.current_dir(dir);
            }
            return output_reply(cmd.output());
        }
        if let Some(target) = rest.last() {
            if rest.first() == Some(&"cat") {
                return exec_cat(cdir.as_deref(), target);
            }
            if rest.first() == Some(&"touch") {
                return exec_touch(&mounts, cdir.as_deref(), target);
            }
        }
        if rest.first() == Some(&"echo") {
            return MockReply::ok(format!("{}\n", rest[1..].join(" ")).into_bytes());
        }
        MockReply::ok(Vec::new())
    }

    fn exec_container_context(
        &self,
        container: &str,
    ) -> Result<
        (
            Vec<serde_json::Value>,
            Option<PathBuf>,
            Vec<(String, String)>,
        ),
        MockReply,
    > {
        let state = self.lock();
        let Some(cid) = resolve_container_id(&state, container) else {
            return Err(MockReply::err(format!("No such container: {container}\n")));
        };
        let val = state
            .containers
            .get(&cid)
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok());
        let mounts = val
            .as_ref()
            .and_then(|v| {
                v.get("Mounts")
                    .and_then(serde_json::Value::as_array)
                    .cloned()
            })
            .unwrap_or_default();
        let ctr_envs = val
            .as_ref()
            .and_then(|v| {
                v.pointer("/Config/Env")
                    .and_then(serde_json::Value::as_array)
            })
            .map(|arr| {
                arr.iter()
                    .filter_map(serde_json::Value::as_str)
                    .filter_map(|s| s.split_once('='))
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .collect()
            })
            .unwrap_or_default();
        let cdir = state.container_dirs.get(&cid).cloned();
        Ok((mounts, cdir, ctr_envs))
    }

    fn docker_start(&self, id: &str) -> MockReply {
        let mut state = self.lock();
        let Some(resolved) = resolve_container_id(&state, id) else {
            return MockReply::err(format!("No such container: {id}\n"));
        };
        if let Some(bytes) = state.containers.get_mut(&resolved) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["State"]["Running"] = serde_json::json!(true);
                val["State"]["Status"] = serde_json::json!("running");
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
        MockReply::ok(format!("{resolved}\n"))
    }

    fn docker_wait(&self, containers: &[&str]) -> MockReply {
        let mut out = String::new();
        for container in containers {
            let fut = self.wait_container(container);
            match crate::block_on_io(fut) {
                Ok(code) => {
                    out.push_str(&code.to_string());
                    out.push('\n');
                }
                Err(err) => return MockReply::err(format!("{err}\n")),
            }
        }
        MockReply::ok(out.into_bytes())
    }

    fn docker_stop(&self, rest: &[&str], bound: Duration) -> MockReply {
        let mut timeout = None;
        let mut ids = Vec::new();
        let mut i = 0;
        while i < rest.len() {
            if (rest[i] == "-t" || rest[i] == "--time") && i + 1 < rest.len() {
                timeout = rest[i + 1].parse::<u64>().ok();
                i += 2;
            } else {
                ids.push(rest[i]);
                i += 1;
            }
        }
        for id in ids {
            if let Err(err) = self.stop_container(id, timeout, bound) {
                return MockReply::err(format!("{err}\n"));
            }
        }
        MockReply::ok(Vec::new())
    }

    fn docker_ps(&self, rest: &[&str]) -> MockReply {
        let all = rest.contains(&"-a") || rest.contains(&"--all");
        let label_filters = parse_label_filters_from_args(rest);
        let state = self.lock();
        let mut ids = Vec::new();
        for (cid, bytes) in &state.containers {
            let Ok(val) = serde_json::from_slice::<serde_json::Value>(bytes) else {
                continue;
            };
            let running = val
                .pointer("/State/Running")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            if !all && !running {
                continue;
            }
            let labels = val
                .pointer("/Config/Labels")
                .and_then(serde_json::Value::as_object);
            if matches_label_filters(labels, &label_filters) {
                ids.push(cid.clone());
            }
        }
        lines_reply(&ids)
    }

    fn docker_commit(&self, container: &str) -> MockReply {
        let mut state = self.lock();
        let (parent, labels) = resolve_container_id(&state, container)
            .and_then(|cid| state.containers.get(&cid))
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(bytes).ok())
            .map(|val| {
                let parent = val
                    .get("Image")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let labels = val
                    .pointer("/Config/Labels")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!({}));
                (parent, labels)
            })
            .unwrap_or_else(|| (String::new(), serde_json::json!({})));
        state.next_seq += 1;
        let id = synthetic_digest(&format!("commit:{container}:{}", state.next_seq));
        let inspect = serde_json::json!({
            "Id": id,
            "Parent": parent,
            "RepoTags": [],
            "RepoDigests": [],
            "Size": 1024,
            "Created": "2026-01-01T00:00:00Z",
            "Config": { "Labels": labels },
            "Labels": labels,
        });
        state.images.insert(id.clone(), inspect);
        MockReply::ok(format!("{id}\n"))
    }

    fn docker_volume_create(&self, rest: &[&str], bound: Duration) -> MockReply {
        let (name, labels) = parse_name_and_labels(rest);
        match self.create_volume(&name, &labels, bound) {
            Ok(_) => MockReply::ok(format!("{name}\n")),
            Err(err) => MockReply::err(format!("{err}\n")),
        }
    }

    fn docker_volume_ls(&self, rest: &[&str], bound: Duration) -> MockReply {
        let label_filters = parse_label_filters_from_args(rest);
        let names: Vec<String> = self
            .list_volumes(bound)
            .unwrap_or_default()
            .into_iter()
            .filter(|v| {
                let labels = v.get("Labels").and_then(serde_json::Value::as_object);
                matches_label_filters(labels, &label_filters)
            })
            .filter_map(|v| {
                v.get("Name")
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        lines_reply(&names)
    }

    fn docker_network_create(&self, rest: &[&str]) -> MockReply {
        let (name, label_map) = parse_name_and_labels(rest);
        let labels: serde_json::Map<String, serde_json::Value> = label_map
            .into_iter()
            .map(|(k, v)| (k, serde_json::Value::String(v)))
            .collect();
        let id = synthetic_digest(&format!("net:{name}"))
            .trim_start_matches("sha256:")
            .to_owned();
        self.insert_network(
            id.clone(),
            serde_json::json!({ "Id": id, "Name": name, "Labels": labels }),
        );
        MockReply::ok(format!("{id}\n"))
    }

    fn docker_network_inspect(&self, rest: &[&str]) -> MockReply {
        let state = self.lock();
        let mut found = Vec::new();
        for target in rest.iter().copied().filter(|a| !a.starts_with('-')) {
            if let Some(val) = state.networks.values().find(|n| {
                n.get("Id").and_then(serde_json::Value::as_str) == Some(target)
                    || n.get("Name").and_then(serde_json::Value::as_str) == Some(target)
            }) {
                found.push(val.clone());
            } else {
                return MockReply::err(format!("No such network: {target}\n"));
            }
        }
        MockReply::ok(serde_json::to_vec(&found).unwrap_or_default())
    }

    fn docker_network_ls(&self, rest: &[&str], bound: Duration) -> MockReply {
        let label_filters = parse_label_filters_from_args(rest);
        let format_name = rest
            .windows(2)
            .any(|w| w[0] == "--format" && w[1].contains(".Name"));
        let key = if format_name { "Name" } else { "Id" };
        let ids: Vec<String> = self
            .list_networks(bound)
            .unwrap_or_default()
            .into_iter()
            .filter(|v| {
                let labels = v.get("Labels").and_then(serde_json::Value::as_object);
                matches_label_filters(labels, &label_filters)
            })
            .filter_map(|v| {
                v.get(key)
                    .and_then(serde_json::Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        lines_reply(&ids)
    }
}
