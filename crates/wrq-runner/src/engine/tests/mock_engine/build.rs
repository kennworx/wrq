impl MockEngine {
    fn engine_build_image(
        &self,
        args: &[String],
        _envs: &[(String, String)],
        _bound: Duration,
    ) -> io::Result<Output> {
        self.run_hook(&format!("build {}", args.join(" ")))?;
        let build_hook = self.lock().build_hook.clone();
        if let Some(hook) = build_hook {
            if let Some(res) = hook(self, args) {
                return res;
            }
        }
        let mut state = self.lock();
        state.calls.push(format!("build {}", args.join(" ")));
        let mut tag = String::new();
        let mut iidfile: Option<String> = None;
        let mut dockerfile: Option<String> = None;
        let mut labels = serde_json::Map::new();
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "--tag" | "-t" if i + 1 < args.len() => {
                    tag.clone_from(&args[i + 1]);
                    i += 2;
                }
                "--iidfile" if i + 1 < args.len() => {
                    iidfile = Some(args[i + 1].clone());
                    i += 2;
                }
                "--file" | "-f" if i + 1 < args.len() => {
                    dockerfile = Some(args[i + 1].clone());
                    i += 2;
                }
                "--label" if i + 1 < args.len() => {
                    if let Some((k, v)) = args[i + 1].split_once('=') {
                        labels.insert(k.to_owned(), serde_json::Value::String(v.to_owned()));
                    }
                    i += 2;
                }
                _ => i += 1,
            }
        }
        if let Some(df) = &dockerfile {
            if let Ok(content) = fs::read_to_string(df) {
                if content.lines().any(|line| line.trim() == "RUN false") {
                    return Ok(err_output(
                        b"Error response from daemon: RUN false failed\n".to_vec(),
                    ));
                }
            }
        }
        let id = synthetic_digest(&format!("build:{tag}:{}", state.next_seq));
        state.next_seq += 1;
        if !tag.is_empty() {
            for img in state.images.values_mut() {
                if let Some(tags) = img
                    .get_mut("RepoTags")
                    .and_then(serde_json::Value::as_array_mut)
                {
                    tags.retain(|t| t.as_str() != Some(tag.as_str()));
                }
            }
        }
        let repo_tags = if tag.is_empty() {
            serde_json::json!([])
        } else {
            serde_json::json!([tag])
        };
        let inspect = serde_json::json!({
            "Id": id,
            "RepoTags": repo_tags,
            "RepoDigests": [],
            "Size": 4096,
            "Created": "2026-01-01T00:00:00Z",
            "Config": { "Labels": labels }
        });
        state.images.insert(id.clone(), inspect);
        if let Some(path) = iidfile {
            let _ = fs::write(path, format!("{id}\n"));
        }
        Ok(ok_output(
            format!("Successfully built {}\n", &id[7..19]).into_bytes(),
        ))
    }
}
