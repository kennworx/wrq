struct ParsedCreateArgs {
    name: Option<String>,
    labels: serde_json::Map<String, serde_json::Value>,
    mounts: Vec<serde_json::Value>,
    networks: serde_json::Map<String, serde_json::Value>,
    image_ref: String,
}

fn parse_create_args(rest: &[&str]) -> ParsedCreateArgs {
    let mut name = None;
    let mut labels = serde_json::Map::new();
    let mut mounts = Vec::new();
    let mut networks = serde_json::Map::new();
    let mut positional = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        match rest[i] {
            "--name" if i + 1 < rest.len() => {
                name = Some(rest[i + 1].to_owned());
                i += 2;
            }
            "--network" if i + 1 < rest.len() => {
                networks.insert(rest[i + 1].to_owned(), serde_json::json!({}));
                i += 2;
            }
            "--label" | "-l" if i + 1 < rest.len() => {
                if let Some((k, v)) = rest[i + 1].split_once('=') {
                    labels.insert(k.to_owned(), serde_json::Value::String(v.to_owned()));
                }
                i += 2;
            }
            "-v" | "--volume" if i + 1 < rest.len() => {
                if let Some(m) = parse_volume_flag(rest[i + 1]) {
                    mounts.push(m);
                }
                i += 2;
            }
            arg if arg.starts_with('-') => i += 1,
            arg => {
                positional.push(arg);
                i += 1;
            }
        }
    }
    let image_ref = positional
        .first()
        .copied()
        .unwrap_or("alpine:latest")
        .to_owned();
    ParsedCreateArgs {
        name,
        labels,
        mounts,
        networks,
        image_ref,
    }
}

fn parse_volume_flag(spec: &str) -> Option<serde_json::Value> {
    let parts: Vec<&str> = spec.split(':').collect();
    if parts.len() < 2 {
        return None;
    }
    if !parts[0].starts_with('/') && !parts[0].starts_with('.') {
        Some(serde_json::json!({
            "Type": "volume",
            "Name": parts[0],
            "Destination": parts[1],
        }))
    } else {
        Some(serde_json::json!({
            "Type": "bind",
            "Source": parts[0],
            "Destination": parts[1],
        }))
    }
}

fn ensure_mount_volumes(
    state: &mut MockEngineState,
    mounts: &[serde_json::Value],
    created_ts: &str,
) {
    for mount in mounts {
        if mount.get("Type").and_then(serde_json::Value::as_str) != Some("volume") {
            continue;
        }
        if let Some(vname) = mount.get("Name").and_then(serde_json::Value::as_str) {
            state.volumes.entry(vname.to_owned()).or_insert_with(|| {
                serde_json::json!({
                    "Name": vname,
                    "Labels": {},
                    "CreatedAt": created_ts,
                })
            });
        }
    }
}

fn now_rfc3339() -> String {
    let now_ms = i64::try_from(crate::clock::now_ms()).unwrap_or(i64::MAX);
    chrono::DateTime::from_timestamp_millis(now_ms)
        .map_or_else(|| "2026-01-01T00:00:00Z".to_owned(), |dt| dt.to_rfc3339())
}

fn parse_label_filter(expr: &str) -> (String, Option<String>) {
    if let Some((k, v)) = expr.split_once('=') {
        (k.to_owned(), Some(v.to_owned()))
    } else {
        (expr.to_owned(), None)
    }
}

fn parse_label_filters_from_args(rest: &[&str]) -> Vec<(String, Option<String>)> {
    let mut filters = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--filter" && i + 1 < rest.len() {
            if let Some(expr) = rest[i + 1].strip_prefix("label=") {
                filters.push(parse_label_filter(expr));
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    filters
}

fn parse_container_ls_args<'a>(
    rest: &[&'a str],
) -> (Vec<(String, Option<String>)>, Vec<String>, Option<&'a str>) {
    let mut label_filters = Vec::new();
    let mut id_filters = Vec::new();
    let mut format = None;
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--filter" && i + 1 < rest.len() {
            if let Some(expr) = rest[i + 1].strip_prefix("label=") {
                label_filters.push(parse_label_filter(expr));
            } else if let Some(id) = rest[i + 1].strip_prefix("id=") {
                id_filters.push(id.to_owned());
            }
            i += 2;
        } else if rest[i] == "--format" && i + 1 < rest.len() {
            format = Some(rest[i + 1]);
            i += 2;
        } else {
            i += 1;
        }
    }
    (label_filters, id_filters, format)
}

fn matches_label_filters(
    labels: Option<&serde_json::Map<String, serde_json::Value>>,
    filters: &[(String, Option<String>)],
) -> bool {
    filters.iter().all(|(k, v)| match (labels, v) {
        (Some(map), Some(expected)) => {
            map.get(k).and_then(serde_json::Value::as_str) == Some(expected.as_str())
        }
        (Some(map), None) => map.contains_key(k),
        _ => false,
    })
}

fn parse_name_and_labels(rest: &[&str]) -> (String, BTreeMap<String, String>) {
    let mut labels = BTreeMap::new();
    let mut name = String::new();
    let mut i = 0;
    while i < rest.len() {
        if rest[i] == "--label" && i + 1 < rest.len() {
            if let Some((k, v)) = rest[i + 1].split_once('=') {
                labels.insert(k.to_owned(), v.to_owned());
            }
            i += 2;
        } else if !rest[i].starts_with('-') {
            name = rest[i].to_owned();
            i += 1;
        } else {
            i += 1;
        }
    }
    (name, labels)
}

fn format_container_inspect(fmt: &str, val: &serde_json::Value, raw: &[u8]) -> String {
    match fmt {
        "{{.Image}}" => val
            .get("Image")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned(),
        "{{.HostConfig.CpusetCpus}}" => val
            .pointer("/HostConfig/CpusetCpus")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned(),
        "{{.State.Status}}" => val
            .pointer("/State/Status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_owned(),
        "{{.State.Running}}" => val
            .pointer("/State/Running")
            .and_then(serde_json::Value::as_bool)
            .map_or("false", |b| if b { "true" } else { "false" })
            .to_owned(),
        other => {
            if let Some(key) = other
                .strip_prefix("{{index .Config.Labels \"")
                .and_then(|s| s.strip_suffix("\"}}"))
            {
                val.pointer("/Config/Labels")
                    .and_then(|l| l.get(key))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_owned()
            } else {
                String::from_utf8_lossy(raw).into_owned()
            }
        }
    }
}

fn image_matches_ref(v: &serde_json::Value, filter_ref: Option<&str>) -> bool {
    let Some(target) = filter_ref else {
        return true;
    };
    let with_latest = if target.contains(':') {
        target.to_owned()
    } else {
        format!("{target}:latest")
    };
    v.get("Id").and_then(serde_json::Value::as_str) == Some(target)
        || v.get("RepoTags")
            .and_then(serde_json::Value::as_array)
            .is_some_and(|tags| {
                tags.iter()
                    .any(|t| t.as_str() == Some(target) || t.as_str() == Some(with_latest.as_str()))
            })
}

fn copy_file_to_path(source: &Path, dst: &str) -> MockReply {
    let target = Path::new(dst);
    if let Some(parent) = target.parent() {
        let _ = fs::create_dir_all(parent);
    }
    match fs::copy(source, target) {
        Ok(_) => MockReply::ok(Vec::new()),
        Err(err) => MockReply::err(format!("{err}\n")),
    }
}

fn copy_dir_rec(from: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let dest = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir_rec(&entry.path(), &dest)?;
        } else {
            fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

fn exec_cat(cdir: Option<&Path>, target: &str) -> MockReply {
    if let Some(dir) = cdir {
        let host_path = dir.join(target.trim_start_matches('/'));
        if let Ok(bytes) = fs::read(&host_path) {
            return MockReply::ok(bytes);
        }
    }
    MockReply::err(format!("cat: {target}: No such file or directory\n"))
}

fn exec_touch(mounts: &[serde_json::Value], cdir: Option<&Path>, target: &str) -> MockReply {
    for m in mounts {
        let dst = m
            .get("Destination")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        let rw = m
            .get("RW")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        if !rw && !dst.is_empty() && target.starts_with(dst) {
            return MockReply::err("Read-only file system\n");
        }
    }
    if let Some(dir) = cdir {
        let file = dir.join(target.trim_start_matches('/'));
        if let Some(parent) = file.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let _ = fs::write(file, b"");
    }
    MockReply::ok(Vec::new())
}

fn lines_reply(lines: &[String]) -> MockReply {
    MockReply::ok(if lines.is_empty() {
        Vec::new()
    } else {
        format!("{}\n", lines.join("\n")).into_bytes()
    })
}

fn unit_reply(res: io::Result<()>) -> MockReply {
    match res {
        Ok(()) => MockReply::ok(Vec::new()),
        Err(err) => MockReply::err(format!("{err}\n")),
    }
}

fn output_reply(res: io::Result<std::process::Output>) -> MockReply {
    match res {
        Ok(out) => MockReply {
            code: out.status.code().unwrap_or(1),
            stdout: out.stdout,
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        },
        Err(err) => MockReply::err(format!("{err}\n")),
    }
}

fn resolve_image_key(state: &MockEngineState, reference: &str) -> Option<String> {
    if state.images.contains_key(reference) {
        return Some(reference.to_owned());
    }
    state
        .images
        .iter()
        .find(|(_, img)| {
            img.get("Id").and_then(serde_json::Value::as_str) == Some(reference)
                || img
                    .get("RepoTags")
                    .and_then(serde_json::Value::as_array)
                    .is_some_and(|tags| tags.iter().any(|t| t.as_str() == Some(reference)))
        })
        .map(|(k, _)| k.clone())
}

fn synthetic_digest(seed: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(7 + 64);
    hex.push_str("sha256:");
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn resolve_container_id(state: &MockEngineState, reference: &str) -> Option<String> {
    if state.containers.contains_key(reference) {
        return Some(reference.to_owned());
    }
    state.containers.iter().find_map(|(id, bytes)| {
        let val = serde_json::from_slice::<serde_json::Value>(bytes).ok()?;
        let name = val.get("Name").and_then(serde_json::Value::as_str)?;
        let trimmed = name.strip_prefix('/').unwrap_or(name);
        (trimmed == reference || name == reference).then(|| id.clone())
    })
}

fn frame_log(stream: u8, bytes: &[u8]) -> Vec<u8> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(8 + bytes.len());
    out.push(stream);
    out.extend_from_slice(&[0, 0, 0]);
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    out
}

fn copy_dir_all(src: &Path, dst: &Path) {
    let Ok(entries) = fs::read_dir(src) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let target = dst.join(entry.file_name());
        if path.is_dir() {
            let _ = fs::create_dir_all(&target);
            copy_dir_all(&path, &target);
        } else {
            let _ = fs::copy(&path, &target);
        }
    }
}
