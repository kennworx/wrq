impl MockEngine {
    fn engine_copy_from_container(
        &self,
        container: &str,
        path: &str,
        bound: Duration,
    ) -> io::Result<Vec<u8>> {
        let started = std::time::Instant::now();
        self.run_hook(&format!("cp {container}:{path}"))?;
        if started.elapsed() > bound {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("docker cp {container}:{path} timed out"),
            ));
        }
        let copy_hook = self.lock().copy_hook.clone();
        if let Some(hook) = copy_hook {
            if let Some(res) = hook(self, container, path) {
                return res;
            }
        }
        let mut state = self.lock();
        state.calls.push(format!("cp {container}:{path}"));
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
                    format!("no filesystem for container {resolved}"),
                )
            })?;
        let mount_path = state
            .containers
            .get(&resolved)
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
            .and_then(|v| {
                let mounts = v.get("Mounts")?.as_array()?;
                let norm = format!("/{}", path.trim_start_matches('/'));
                for m in mounts {
                    let dst = m.get("Destination")?.as_str()?;
                    let src = m.get("Source")?.as_str()?;
                    if norm == dst {
                        return Some(PathBuf::from(src));
                    }
                    let prefix = format!("{}/", dst.trim_end_matches('/'));
                    if let Some(rest) = norm.strip_prefix(&prefix) {
                        return Some(PathBuf::from(src).join(rest));
                    }
                }
                None
            });
        let image_root = state
            .containers
            .get(&resolved)
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
            .and_then(|v| {
                let img = v
                    .pointer("/Config/Image")
                    .or_else(|| v.get("Image"))
                    .and_then(serde_json::Value::as_str)?;
                resolve_image_key(&state, img)
                    .and_then(|k| state.image_dirs.get(&k).cloned())
                    .or_else(|| state.image_dirs.get(img).cloned())
            });
        drop(state);

        let rel = path.trim_start_matches('/');
        let mut host_path = root_dir.join(rel);
        if !host_path.exists() {
            if let Some(mp) = mount_path {
                if mp.exists() {
                    host_path = mp;
                }
            }
        }
        if !host_path.exists() {
            if let Some(ir) = image_root {
                let candidate = ir.join(rel);
                if candidate.exists() {
                    host_path = candidate;
                }
            }
        }
        if !host_path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("docker cp: Could not find the file {path} in container {container}"),
            ));
        }
        let mut archive = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut archive);
            builder.follow_symlinks(false);
            if host_path.is_dir() {
                let name = host_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(".");
                builder.append_dir_all(name, &host_path)?;
            } else {
                let name = host_path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file");
                let mut file = fs::File::open(&host_path)?;
                builder.append_file(name, &mut file)?;
            }
            builder.finish()?;
        }
        Ok(archive)
    }

    fn engine_container_diff(&self, id: &str, _bound: Duration) -> io::Result<Vec<u8>> {
        self.run_hook(&format!("diff {id}"))?;
        let mut state = self.lock();
        state.calls.push(format!("diff {id}"));
        let resolved = resolve_container_id(&state, id).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("No such container: {id}"))
        })?;
        let Some(root) = state.container_dirs.get(&resolved).cloned() else {
            return Ok(Vec::new());
        };
        drop(state);
        let mut lines = Vec::new();
        fn walk_diff(base: &Path, dir: &Path, out: &mut Vec<String>) {
            if let Ok(entries) = fs::read_dir(dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if let Ok(rel) = path.strip_prefix(base) {
                        out.push(format!("A /{}", rel.display()));
                    }
                    if path.is_dir() {
                        walk_diff(base, &path, out);
                    }
                }
            }
        }
        walk_diff(&root, &root, &mut lines);
        lines.sort();
        let mut out = lines.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        Ok(out.into_bytes())
    }
}
