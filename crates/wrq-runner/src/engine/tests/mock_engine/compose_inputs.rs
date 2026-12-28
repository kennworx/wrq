fn interpolate_env(input: &str, envs: &BTreeMap<String, String>) -> io::Result<String> {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'$' {
            out.push('$');
            i += 2;
        } else if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            if let Some(end) = input[i + 2..].find('}') {
                let expr = &input[i + 2..i + 2 + end];
                let val = if let Some((var, default)) = expr.split_once(":-") {
                    envs.get(var)
                        .filter(|v| !v.is_empty())
                        .map_or(default, String::as_str)
                } else if let Some((var, msg)) = expr.split_once(":?") {
                    if let Some(v) = envs.get(var).filter(|v| !v.is_empty()) {
                        v.as_str()
                    } else {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("required variable {var} is missing a value: {msg}"),
                        ));
                    }
                } else if let Some((var, msg)) = expr.split_once('?') {
                    if let Some(v) = envs.get(var) {
                        v.as_str()
                    } else {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("required variable {var} is missing a value: {msg}"),
                        ));
                    }
                } else if let Some((var, default)) = expr.split_once('-') {
                    envs.get(var).map_or(default, String::as_str)
                } else {
                    envs.get(expr).map_or("", String::as_str)
                };
                out.push_str(val);
                i += 2 + end + 1;
                continue;
            }
            out.push('$');
            i += 1;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    Ok(out)
}

fn interpolate_yaml(
    value: &mut serde_json::Value,
    envs: &BTreeMap<String, String>,
) -> io::Result<()> {
    match value {
        serde_json::Value::String(s) => *s = interpolate_env(s, envs)?,
        serde_json::Value::Array(items) => {
            for item in items {
                interpolate_yaml(item, envs)?;
            }
        }
        serde_json::Value::Object(map) => {
            for val in map.values_mut() {
                interpolate_yaml(val, envs)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn merge_json(base: &mut serde_json::Value, overlay: serde_json::Value) {
    match (base, overlay) {
        (serde_json::Value::Object(a), serde_json::Value::Object(b)) => {
            for (k, v) in b {
                if v.as_str() == Some("__wrq_compose_reset__") {
                    a.remove(&k);
                    continue;
                }
                if let Some(inner) = v
                    .as_object()
                    .and_then(|m| m.get("__wrq_compose_override__"))
                    .cloned()
                {
                    a.insert(k, strip_compose_tags(inner));
                    continue;
                }
                if matches!(k.as_str(), "logging" | "driver_opts") {
                    a.insert(k, strip_compose_tags(v));
                    continue;
                }
                if k == "volumes" {
                    if let (Some(serde_json::Value::Array(dst)), serde_json::Value::Array(src)) =
                        (a.get_mut(&k), &v)
                    {
                        dst.extend(src.iter().cloned().map(strip_compose_tags));
                        continue;
                    }
                }
                match a.get_mut(&k) {
                    Some(existing) => merge_json(existing, v),
                    None => {
                        a.insert(k, strip_compose_tags(v));
                    }
                }
            }
        }
        (slot, val) => *slot = strip_compose_tags(val),
    }
}

fn strip_compose_tags(val: serde_json::Value) -> serde_json::Value {
    match val {
        serde_json::Value::Object(mut map) => {
            if let Some(inner) = map.remove("__wrq_compose_override__") {
                return strip_compose_tags(inner);
            }
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                if v.as_str() == Some("__wrq_compose_reset__") {
                    continue;
                }
                out.insert(k, strip_compose_tags(v));
            }
            serde_json::Value::Object(out)
        }
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.into_iter().map(strip_compose_tags).collect())
        }
        other => other,
    }
}

fn ok_output(stdout: Vec<u8>) -> Output {
    Output {
        status: ExitStatus::default(),
        stdout,
        stderr: Vec::new(),
    }
}

fn err_output(stderr: impl Into<Vec<u8>>) -> Output {
    #[cfg(unix)]
    let status = std::os::unix::process::ExitStatusExt::from_raw(1 << 8);
    #[cfg(not(unix))]
    let status = ExitStatus::default();
    Output {
        status,
        stdout: Vec::new(),
        stderr: stderr.into(),
    }
}

fn yaml_to_json(val: serde_norway::Value) -> serde_json::Value {
    match val {
        serde_norway::Value::Null => serde_json::Value::Null,
        serde_norway::Value::Bool(b) => serde_json::Value::Bool(b),
        serde_norway::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                serde_json::json!(i)
            } else if let Some(u) = n.as_u64() {
                serde_json::json!(u)
            } else if let Some(f) = n.as_f64() {
                serde_json::json!(f)
            } else {
                serde_json::Value::Null
            }
        }
        serde_norway::Value::String(s) => serde_json::Value::String(s),
        serde_norway::Value::Sequence(seq) => {
            serde_json::Value::Array(seq.into_iter().map(yaml_to_json).collect())
        }
        serde_norway::Value::Mapping(map) => {
            let mut obj = serde_json::Map::new();
            for (k, v) in map {
                let key = match k {
                    serde_norway::Value::String(s) => s,
                    other => serde_norway::to_string(&other)
                        .unwrap_or_default()
                        .trim()
                        .to_owned(),
                };
                obj.insert(key, yaml_to_json(v));
            }
            serde_json::Value::Object(obj)
        }
        serde_norway::Value::Tagged(tagged) => {
            if tagged.tag == "!reset" {
                serde_json::Value::String("__wrq_compose_reset__".to_owned())
            } else if tagged.tag == "!override" {
                serde_json::json!({ "__wrq_compose_override__": yaml_to_json(tagged.value) })
            } else {
                yaml_to_json(tagged.value)
            }
        }
    }
}

fn parse_compose_files(
    files: &[PathBuf],
    envs: &BTreeMap<String, String>,
) -> io::Result<serde_json::Value> {
    let mut merged = serde_json::json!({ "services": {} });
    for file in files {
        let text = fs::read_to_string(file)?;
        let raw: serde_norway::Value = serde_norway::from_str(&text)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))?;
        let mut doc = yaml_to_json(raw);
        if let Some(parent) = file.parent() {
            if let Some(services) = doc
                .get_mut("services")
                .and_then(serde_json::Value::as_object_mut)
            {
                let mut resolved_extends = Vec::new();
                for (name, svc) in services.iter() {
                    if let Some(ext) = svc.get("extends").and_then(serde_json::Value::as_object) {
                        if let (Some(ext_file), Some(ext_svc)) = (
                            ext.get("file").and_then(serde_json::Value::as_str),
                            ext.get("service").and_then(serde_json::Value::as_str),
                        ) {
                            let ext_path = parent.join(ext_file);
                            if let Ok(ext_text) = fs::read_to_string(&ext_path) {
                                if let Ok(ext_raw) =
                                    serde_norway::from_str::<serde_norway::Value>(&ext_text)
                                {
                                    let ext_json = yaml_to_json(ext_raw);
                                    if let Some(base_svc) = ext_json
                                        .get("services")
                                        .and_then(|s| s.get(ext_svc))
                                        .cloned()
                                    {
                                        let mut combined = base_svc;
                                        merge_json(&mut combined, svc.clone());
                                        if let Some(obj) = combined.as_object_mut() {
                                            obj.remove("extends");
                                        }
                                        resolved_extends.push((name.clone(), combined));
                                    }
                                }
                            }
                        }
                    }
                }
                for (name, combined) in resolved_extends {
                    services.insert(name, combined);
                }
            }
        }
        interpolate_yaml(&mut doc, envs)?;
        merge_json(&mut merged, doc);
    }
    Ok(merged)
}

fn extract_compose_flags(args: &[String]) -> (String, Vec<PathBuf>, Vec<String>) {
    let mut project = String::new();
    let mut project_dir: Option<PathBuf> = None;
    let mut files = Vec::new();
    let mut rest = Vec::new();
    let mut i = 0;
    while args.get(i).map(String::as_str) == Some("compose") {
        i += 1;
    }
    while i < args.len() {
        match args[i].as_str() {
            "--project-name" | "-p" if i + 1 < args.len() => {
                project.clone_from(&args[i + 1]);
                i += 2;
            }
            "--project-directory" if i + 1 < args.len() => {
                project_dir = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--env-file" | "--profile" if i + 1 < args.len() => {
                i += 2;
            }
            "--file" | "-f" if i + 1 < args.len() => {
                let p = PathBuf::from(&args[i + 1]);
                if p.is_relative() {
                    if let Some(dir) = &project_dir {
                        files.push(dir.join(p));
                    } else {
                        files.push(p);
                    }
                } else {
                    files.push(p);
                }
                i += 2;
            }
            _ => {
                rest.extend(args[i..].iter().cloned());
                break;
            }
        }
    }
    (project, files, rest)
}

fn parse_labels_from_service(
    service: &serde_json::Value,
    project: &str,
    service_name: &str,
) -> serde_json::Map<String, serde_json::Value> {
    let mut labels = serde_json::Map::new();
    labels.insert(
        "com.docker.compose.project".to_owned(),
        serde_json::Value::String(project.to_owned()),
    );
    labels.insert(
        "com.docker.compose.service".to_owned(),
        serde_json::Value::String(service_name.to_owned()),
    );
    match service.get("labels") {
        Some(serde_json::Value::Object(map)) => {
            for (k, v) in map {
                let text = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
                labels.insert(k.clone(), serde_json::Value::String(text));
            }
        }
        Some(serde_json::Value::Array(items)) => {
            for item in items {
                if let Some(pair) = item.as_str() {
                    if let Some((k, v)) = pair.split_once('=') {
                        labels.insert(k.to_owned(), serde_json::Value::String(v.to_owned()));
                    }
                }
            }
        }
        _ => {}
    }
    labels
}

fn parse_compose_bytes(val: &serde_json::Value) -> u64 {
    if let Some(n) = val.as_u64() {
        return n;
    }
    let Some(s) = val.as_str() else {
        return 0;
    };
    let s = s.trim();
    if let Ok(n) = s.parse::<u64>() {
        return n;
    }
    let lower = s.to_ascii_lowercase();
    for (suffix, mult) in [
        ("gib", 1_u64 << 30),
        ("gb", 1_u64 << 30),
        ("g", 1_u64 << 30),
        ("mib", 1_u64 << 20),
        ("mb", 1_u64 << 20),
        ("m", 1_u64 << 20),
        ("kib", 1_u64 << 10),
        ("kb", 1_u64 << 10),
        ("k", 1_u64 << 10),
        ("b", 1),
    ] {
        if let Some(num) = lower.strip_suffix(suffix) {
            if let Ok(n) = num.trim().parse::<u64>() {
                return n.saturating_mul(mult);
            }
        }
    }
    0
}

fn parse_compose_nano_cpus(val: &serde_json::Value) -> u64 {
    if let Some(f) = val.as_f64() {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        return (f * 1_000_000_000.0) as u64;
    }
    if let Some(s) = val.as_str() {
        if let Ok(f) = s.trim().parse::<f64>() {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            return (f * 1_000_000_000.0) as u64;
        }
    }
    0
}

fn extract_service_command(service: &serde_json::Value) -> Vec<String> {
    let mut out = match service.get("entrypoint") {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        Some(serde_json::Value::String(s)) if !s.is_empty() => {
            vec!["sh".to_owned(), "-c".to_owned(), s.clone()]
        }
        _ => Vec::new(),
    };
    let cmd: Vec<String> = match service.get("command") {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        Some(serde_json::Value::String(s)) => {
            if out.is_empty() {
                vec!["sh".to_owned(), "-c".to_owned(), s.clone()]
            } else {
                vec![s.clone()]
            }
        }
        _ => Vec::new(),
    };
    out.extend(cmd);
    if out.is_empty() {
        vec!["true".to_owned()]
    } else {
        out
    }
}
