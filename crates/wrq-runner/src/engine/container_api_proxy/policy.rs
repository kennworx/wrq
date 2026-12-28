//! CI container-create request policy.
//! Canonicalizes fields and enforces placement, ownership labels and allowed mounts.

use super::{fs, io, GithubProxyPolicy, Map, Path, Value, GITHUB_POLICY, TASK_OWNER_LABEL};

pub(super) fn canonicalize_fields(
    object: &mut Map<String, Value>,
    fields: &[&str],
) -> Result<(), String> {
    for &field in fields {
        let mut keys = object.keys().filter(|key| {
            // Go's JSON field matching also folds the long s to ASCII S.
            key.eq_ignore_ascii_case(field)
                || (key.contains('ſ') && key.replace('ſ', "s").eq_ignore_ascii_case(field))
        });
        let Some(key) = keys.next() else { continue };
        if keys.next().is_some() {
            return Err(format!("ambiguous {field}"));
        }
        if key.as_str() != field {
            let key = key.clone();
            if let Some(value) = object.remove(&key) {
                object.insert(field.into(), value);
            }
        }
    }
    Ok(())
}

pub(super) fn rewrite_create(
    body: &[u8],
    cpuset: &Path,
    owner: Option<&str>,
    slice: Option<&str>,
) -> Result<Value, String> {
    let mut request: Map<String, Value> =
        serde_json::from_slice(body).map_err(|e| e.to_string())?;
    canonicalize_fields(&mut request, &["HostConfig"])?;
    let mut host = request.remove("HostConfig").unwrap_or_default();
    if host.is_null() {
        host = Value::Object(Map::new());
    }
    let host = host.as_object_mut().ok_or("HostConfig must be an object")?;
    canonicalize_fields(host, &["Binds", "Mounts"])?;
    if let Some(Value::Array(mounts)) = host.get_mut("Mounts") {
        for mount in mounts.iter_mut().filter_map(Value::as_object_mut) {
            canonicalize_fields(mount, &["Type", "Source", "Target"])?;
        }
    }
    for (key, value) in host.iter() {
        if conflicts(key, value, slice.is_some()) {
            return Err(format!("Forgejo container create cannot select {key}"));
        }
    }
    host.retain(|key, _| go_fold(key) != "cpusetcpus");
    let ids = fs::read_to_string(cpuset)
        .map_err(|error| format!("CI placement is unavailable: {error}"))?;
    if ids.is_empty() {
        return Err("CI placement has no CPUs".into());
    }
    host.insert("CpusetCpus".into(), ids.into());
    if let Some(slice) = slice {
        host.retain(|key, _| !key.eq_ignore_ascii_case("CgroupParent"));
        host.insert("CgroupParent".into(), slice.into());
    }
    request.insert("HostConfig".into(), Value::Object(std::mem::take(host)));
    if let Some(owner) = owner {
        label_task(&mut request, owner)?;
    }
    Ok(Value::Object(request))
}

pub(super) fn label_task(request: &mut Map<String, Value>, owner: &str) -> Result<(), String> {
    let keys: Vec<_> = request
        .keys()
        .filter(|key| key.eq_ignore_ascii_case("Labels"))
        .cloned()
        .collect();
    let mut labels = match keys.as_slice() {
        [] => Map::new(),
        [key] => match request.remove(key).unwrap_or_default() {
            Value::Object(labels) => labels,
            Value::Null => Map::new(),
            _ => return Err("Labels must be an object".into()),
        },
        _ => return Err("ambiguous Labels".into()),
    };
    labels.insert(TASK_OWNER_LABEL.into(), owner.into());
    request.insert("Labels".into(), Value::Object(labels));
    Ok(())
}

pub(super) fn go_fold(key: &str) -> String {
    key.chars()
        .map(|ch| match ch {
            '\u{017f}' => 's',
            '\u{212a}' => 'k',
            other => other.to_ascii_lowercase(),
        })
        .collect()
}

pub(super) fn enforce_github_policy(dir: &Path, host: &Value) -> Result<(), String> {
    let bytes = match fs::read(dir.join(GITHUB_POLICY)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("cannot read GitHub CI policy: {error}")),
    };
    let policy: GithubProxyPolicy = serde_json::from_slice(&bytes)
        .map_err(|error| format!("invalid GitHub CI policy: {error}"))?;
    let Some(map) = host.as_object() else {
        return Ok(());
    };
    for (key, value) in map {
        let folded = go_fold(key);
        if matches!(
            folded.as_str(),
            "capadd" | "securityopt" | "devices" | "volumesfrom"
        ) && value.as_array().is_some_and(|items| !items.is_empty())
        {
            return Err(format!("GitHub CI container create cannot set {key}"));
        }
        if matches!(folded.as_str(), "networkmode" | "pidmode" | "ipcmode")
            && value
                .as_str()
                .is_some_and(|mode| mode.starts_with("container:"))
        {
            return Err(format!(
                "GitHub CI container create cannot join another container via {key}"
            ));
        }
    }
    validate_github_binds(map, &policy)?;
    validate_github_mounts(map, &policy)?;
    Ok(())
}

pub(super) fn volume_allowed(source: &str, policy: &GithubProxyPolicy) -> bool {
    if policy.valid_volumes.iter().any(|v| v == source) {
        return true;
    }
    policy.gitlab_project_id.is_some_and(|project_id| {
        source.starts_with("runner-") && source.contains(&format!("-project-{project_id}-"))
    })
}

pub(super) fn validate_github_binds(
    host: &Map<String, Value>,
    policy: &GithubProxyPolicy,
) -> Result<(), String> {
    for (key, value) in host {
        if go_fold(key) != "binds" || value.is_null() {
            continue;
        }
        let binds = value
            .as_array()
            .ok_or_else(|| format!("GitHub CI {key} must be an array"))?;
        for bind in binds {
            let spec = bind
                .as_str()
                .ok_or_else(|| "GitHub CI Binds entry must be a string".to_owned())?;
            let source = spec.split(':').next().unwrap_or("");
            if source.is_empty()
                || source.starts_with('/')
                || source.starts_with('.')
                || source.contains('/')
                || !volume_allowed(source, policy)
            {
                return Err(format!(
                    "GitHub CI container bind/volume {source:?} is not allowed"
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn folded_string_field<'a>(
    obj: &'a Map<String, Value>,
    target: &str,
) -> Result<Option<&'a str>, String> {
    let mut seen = false;
    let mut found = None;
    for (key, value) in obj {
        if go_fold(key) != target {
            continue;
        }
        if seen {
            return Err(format!("GitHub CI Mounts entry has duplicate {target} key"));
        }
        seen = true;
        if !value.is_null() {
            found = Some(
                value
                    .as_str()
                    .ok_or_else(|| format!("GitHub CI Mounts {key} must be a string"))?,
            );
        }
    }
    Ok(found)
}

pub(super) fn validate_github_mounts(
    host: &Map<String, Value>,
    policy: &GithubProxyPolicy,
) -> Result<(), String> {
    for (key, value) in host {
        if go_fold(key) != "mounts" || value.is_null() {
            continue;
        }
        let mounts = value
            .as_array()
            .ok_or_else(|| format!("GitHub CI {key} must be an array"))?;
        for mount in mounts {
            let Some(obj) = mount.as_object() else {
                return Err("GitHub CI Mounts entry must be an object".into());
            };
            let kind = folded_string_field(obj, "type")?.unwrap_or("");
            if kind.eq_ignore_ascii_case("volume") {
                let source = folded_string_field(obj, "source")?.unwrap_or("");
                if !source.is_empty() && !volume_allowed(source, policy) {
                    return Err(format!(
                        "GitHub CI container volume {source:?} is not allowed"
                    ));
                }
            } else if !kind.eq_ignore_ascii_case("tmpfs") {
                return Err(format!(
                    "GitHub CI container mount type {kind:?} is not allowed"
                ));
            }
        }
    }
    Ok(())
}

pub(super) fn conflicts(key: &str, value: &Value, capped: bool) -> bool {
    match go_fold(key).as_str() {
        "cgroupparent" if !capped => false,
        "cpusetcpus" | "cgroupparent" => !value.is_null() && value.as_str() != Some(""),
        "privileged" => !value.is_null() && value.as_bool() != Some(false),
        "networkmode" | "pidmode" | "ipcmode" | "utsmode" | "usermodens" | "usernsmode"
        | "cgroupnsmode" => value.as_str() == Some("host"),
        _ => false,
    }
}
