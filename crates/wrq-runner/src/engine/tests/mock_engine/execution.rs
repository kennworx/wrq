impl MockEngine {
    fn engine_create_container(&self, args: &[String], _bound: Duration) -> io::Result<Output> {
        self.run_hook(&format!("create {}", args.join(" ")))?;
        let mut state = self.lock();
        state.calls.push(args.join(" "));
        let mut name = String::new();
        let mut cpuset = String::new();
        let mut labels = serde_json::Map::new();
        let mut image = String::new();
        let mut cmd_args: Vec<String> = Vec::new();
        let mut entrypoint: Option<String> = None;
        let mut i = 1; // skip "create"
        while i < args.len() {
            if !image.is_empty() {
                cmd_args.push(args[i].clone());
                i += 1;
                continue;
            }
            match args[i].as_str() {
                "--name" if i + 1 < args.len() => {
                    name.clone_from(&args[i + 1]);
                    i += 2;
                }
                "--cpuset-cpus" if i + 1 < args.len() => {
                    cpuset.clone_from(&args[i + 1]);
                    i += 2;
                }
                "--label" | "-l" if i + 1 < args.len() => {
                    if let Some((k, v)) = args[i + 1].split_once('=') {
                        labels.insert(k.to_owned(), serde_json::Value::String(v.to_owned()));
                    }
                    i += 2;
                }
                "--entrypoint" if i + 1 < args.len() => {
                    entrypoint = Some(args[i + 1].clone());
                    i += 2;
                }
                "--network" | "--memory" | "--cpus" | "--user" | "-w" | "--workdir"
                | "--cgroup-parent" | "-e" | "--env" | "-v" | "--volume"
                    if i + 1 < args.len() =>
                {
                    i += 2;
                }
                flag if flag.starts_with('-') => {
                    i += 1;
                }
                _ => {
                    if image.is_empty() {
                        image.clone_from(&args[i]);
                    } else {
                        cmd_args.push(args[i].clone());
                    }
                    i += 1;
                }
            }
        }
        let seq = state.next_seq;
        state.next_seq += 1;
        let id = synthetic_digest(&format!("create-{name}-{seq}"))
            .trim_start_matches("sha256:")
            .to_owned();
        let cname = if name.is_empty() {
            format!("c-{seq}")
        } else {
            name
        };
        let resolved_image = if image.starts_with("sha256:") {
            resolve_image_key(&state, &image).ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("No such image: {image}"))
            })?
        } else {
            resolve_image_key(&state, &image).unwrap_or_else(|| image.clone())
        };
        let cdir = self.root.path().join("roots").join(&id);
        let _ = fs::create_dir_all(&cdir);
        state.container_dirs.insert(id.clone(), cdir);
        let inspect = serde_json::json!({
            "Id": id,
            "Name": format!("/{cname}"),
            "Image": resolved_image,
            "Config": {
                "Image": image,
                "Labels": labels,
                "Entrypoint": entrypoint.map(|e| vec![e]).unwrap_or_default(),
                "Cmd": cmd_args
            },
            "HostConfig": {
                "CpusetCpus": cpuset,
                "RestartPolicy": { "Name": "no" }
            },
            "State": {
                "Status": "created",
                "Running": false,
                "Paused": false,
                "OOMKilled": false,
                "ExitCode": 0,
                "StartedAt": "0001-01-01T00:00:00Z",
                "FinishedAt": "0001-01-01T00:00:00Z"
            },
            "Mounts": [],
            "NetworkSettings": { "Networks": {} }
        });
        state
            .containers
            .insert(id.clone(), serde_json::to_vec(&inspect).unwrap());
        Ok(ok_output(format!("{id}\n").into_bytes()))
    }

    fn engine_start_attach(&self, id: &str, _bound: Duration) -> io::Result<Output> {
        self.run_hook(&format!("start --attach {id}"))?;
        let mut state = self.lock();
        state.calls.push(format!("start --attach {id}"));
        let Some(resolved) = resolve_container_id(&state, id) else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("No such container: {id}"),
            ));
        };
        let (image_ref, cmd) = state
            .containers
            .get(&resolved)
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
            .map(|v| {
                let img = v
                    .pointer("/Config/Image")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .to_owned();
                let cmd: Vec<String> = v
                    .pointer("/Config/Cmd")
                    .and_then(serde_json::Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                (img, cmd)
            })
            .unwrap_or_default();
        let image_root = resolve_image_key(&state, &image_ref)
            .and_then(|k| {
                state
                    .image_source_dirs
                    .get(&k)
                    .filter(|p| p.exists())
                    .or_else(|| state.image_dirs.get(&k))
                    .cloned()
            })
            .or_else(|| {
                state
                    .image_source_dirs
                    .get(&image_ref)
                    .filter(|p| p.exists())
                    .or_else(|| state.image_dirs.get(&image_ref))
                    .cloned()
            });
        if let Some(bytes) = state.containers.get_mut(&resolved) {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
                val["State"]["Status"] = serde_json::json!("exited");
                val["State"]["Running"] = serde_json::json!(false);
                if let Ok(updated) = serde_json::to_vec(&val) {
                    *bytes = updated;
                }
            }
        }
        drop(state);
        // If this is a foreign-tools probe (cmd = ["-c", PROBE]), execute it against image_root.
        if cmd.len() >= 2
            && cmd[0] == "-c"
            && cmd[1].contains("bundled")
            && cmd[1].contains("wrq-tools-exec")
        {
            if let Some(root) = image_root {
                let sh = root.join("bin/sh");
                if !sh.exists() {
                    return Ok(err_output(b"/bin/sh: not found\n".to_vec()));
                }
                let path = format!(
                    "{}:{}:{}",
                    root.join("usr/local/bin").display(),
                    root.join("usr/bin").display(),
                    root.join("bin").display()
                );
                let output = Command::new(&sh)
                    .args(["-c", &cmd[1], "_", &root.display().to_string()])
                    .env("PATH", path)
                    .output()?;
                return Ok(output);
            }
            return Ok(ok_output(b"bundled\n".to_vec()));
        }
        Ok(ok_output(Vec::new()))
    }
}

const MOCK_ENGINE_SCRIPT: &str = r#"#!/bin/sh
cfg=
endless=${TLX_CHECKPOINT_SECS:-}
while [ $# -gt 0 ]; do
  case $1 in
    -config) cfg=$2 ;;
    */slow.tla|*/slow_Quint.tla) endless=1 ;;
  esac
  shift
done
level() { echo "Progress($1) at now: $(($1 * 2)) states generated, $1 distinct states found, 1 states left on queue."; }
if [ -n "$endless" ] || ! grep -q INVARIANT "$cfg"; then
  d=0
  metadir=state/scratch
  if [ -f state/recover/checkpoint/MANIFEST ]; then
    d=$(cat state/recover/checkpoint/MANIFEST)
    case $d in ''|*[!0-9]*) echo 'Error: cannot recover from the checkpoint'; exit 1;; esac
    metadir=state/recover
    echo 'Recovery completed.'
  fi
  mkdir -p $metadir/checkpoint
  while :; do
    d=$((d + 1))
    level $d
    echo $d > $metadir/manifest.new
    mv $metadir/manifest.new $metadir/checkpoint/MANIFEST
    sleep 1
  done
fi
level 1
if grep -qx 'INVARIANT Bad' "$cfg"; then echo 'Error: Invariant Bad is violated.'; exit 12; fi
if grep -qx 'INVARIANT q_inv_NeverAtTheEnd' "$cfg"; then echo 'Error: Invariant q_inv_NeverAtTheEnd is violated.'; exit 12; fi
echo 'Model checking completed. No error has been found.'
"#;

const MOCK_QUINT_SCRIPT: &str = r#"#!/bin/sh
emit=
main=
invariants=
while [ $# -gt 0 ]; do
  case $1 in
    --emit-dir) emit=$2; shift ;;
    --main) main=$2; shift ;;
    --invariants)
      while [ $# -gt 1 ] && [ "${2#--}" = "$2" ]; do invariants="$invariants $2"; shift; done ;;
  esac
  shift
done
mkdir -p "$emit"
printf '%s\n' "---- MODULE ${main}_Quint ----" '====' > "$emit/${main}_Quint.tla"
{
  echo 'INIT q_init'
  echo 'NEXT q_step'
  for name in $invariants; do echo "INVARIANT q_inv_$name"; done
} > "$emit/${main}_Quint.cfg"
"#;

const ENGINE_PINS: [&str; 3] = [
    include_str!("../../../../../../just/deps/tlx.rev"),
    include_str!("../../../../../../just/deps/quint.rev"),
    include_str!("../../../../../../just/deps/apalache.version"),
];

fn install_mock_engines(contents: &Path, supervisor: Option<&Path>, quint: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let engines = contents.join("opt/wrq");
    fs::create_dir_all(engines.join("jars"))?;
    fs::create_dir_all(contents.join("usr/bin"))?;
    let write_exe = |path: PathBuf, script: &str| -> io::Result<()> {
        fs::write(&path, script)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))
    };
    write_exe(engines.join("tlx"), MOCK_ENGINE_SCRIPT)?;
    write_exe(contents.join("usr/bin/java"), MOCK_ENGINE_SCRIPT)?;
    let mut files = vec![("tlx.rev".to_owned(), ENGINE_PINS[0])];
    for jar in ["tla2tools.jar", "CommunityModules-deps.jar"] {
        files.push((format!("jars/{jar}"), jar));
    }
    if quint {
        write_exe(engines.join("quint"), MOCK_QUINT_SCRIPT)?;
        files.extend([
            ("quint.rev".into(), ENGINE_PINS[1]),
            ("apalache.version".into(), ENGINE_PINS[2]),
        ]);
    }
    for (name, text) in files {
        fs::write(engines.join(name), text)?;
    }
    if let Some(supervisor) = supervisor {
        fs::create_dir_all(contents.join("usr/local/bin"))?;
        let target = contents.join("usr/local/bin/wrq");
        let _ = fs::remove_file(&target);
        std::os::unix::fs::symlink(supervisor, target)?;
    }
    Ok(())
}

fn pump_mock_stream<R: io::Read>(
    reader: R,
    state_arc: &Arc<Mutex<MockEngineState>>,
    id: &str,
    stream_num: u8,
    stream_name: &str,
) {
    use std::io::BufRead as _;
    let mut br = io::BufReader::new(reader);
    let mut line = String::new();
    while br.read_line(&mut line).unwrap_or(0) > 0 {
        let stamped = format!("{} {line}", now_rfc3339());
        let framed = frame_log(stream_num, stamped.as_bytes());
        let mut guard = state_arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .logs
            .entry((id.to_owned(), stream_name.to_owned()))
            .or_default()
            .extend_from_slice(&framed);
        line.clear();
    }
}

fn exit_status_code(status: std::process::ExitStatus) -> i64 {
    if let Some(c) = status.code() {
        return i64::from(c);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt as _;
        status.signal().map_or(1, |sig| 128 + i64::from(sig))
    }
    #[cfg(not(unix))]
    {
        1
    }
}

fn spawn_mock_container_monitor(
    state_arc: Arc<Mutex<MockEngineState>>,
    id_owned: String,
    mut child: std::process::Child,
) {
    let _ = std::thread::Builder::new()
        .name(format!("mock-ctr-{}", &id_owned[..8.min(id_owned.len())]))
        .spawn(move || {
            let stderr_handle = child.stderr.take().map(|err_pipe| {
                let st = Arc::clone(&state_arc);
                let cid = id_owned.clone();
                std::thread::spawn(move || {
                    pump_mock_stream(err_pipe, &st, &cid, 2, "stderr");
                })
            });
            if let Some(out_pipe) = child.stdout.take() {
                pump_mock_stream(out_pipe, &state_arc, &id_owned, 1, "stdout");
            }
            if let Some(h) = stderr_handle {
                let _ = h.join();
            }
            let code = child.wait().ok().map_or(1, exit_status_code);
            record_mock_container_exit(&state_arc, &id_owned, code);
        });
}

fn record_mock_container_exit(state_arc: &Arc<Mutex<MockEngineState>>, id_owned: &str, code: i64) {
    let mut guard = state_arc
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.container_pids.remove(id_owned);
    if let Some(bytes) = guard.containers.get_mut(id_owned) {
        if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(bytes) {
            if val
                .pointer("/State/Status")
                .and_then(serde_json::Value::as_str)
                == Some("exited")
            {
                return;
            }
            val["State"]["Status"] = serde_json::json!("exited");
            val["State"]["Running"] = serde_json::json!(false);
            val["State"]["ExitCode"] = serde_json::json!(code);
            val["State"]["FinishedAt"] = serde_json::json!(now_rfc3339());
            if let Ok(updated) = serde_json::to_vec(&val) {
                *bytes = updated;
            }
        }
    }
    guard.exit_codes.insert(id_owned.to_owned(), code);
}
