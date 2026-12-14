//! What wrq reads of a compose file: which services a job starts, what they mount, and which volumes
//! and networks the project creates. Nothing is run and nothing is interpolated.
//!
//! The reading follows `extends` (within the file and into other files, through the `read`
//! function the caller supplies), because a service takes its dependencies and its mounts from the
//! service it extends. It merges them as Compose does: mounts by their target, so a mount of the
//! extending service replaces the extended one at the same path; dependency lists add up.
//!
//! What a service needs started is what Compose's own model says: `depends_on`, and the services it
//! names in `links`, `volumes_from` and a `service:` value of `network_mode`, `ipc` or `pid`, for
//! Compose adds each of those to `depends_on` itself.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Component, Path, PathBuf};

use serde_norway::{Mapping, Value};

/// Reads a file by its absolute path.
type Reader<'a> = &'a dyn Fn(&Path) -> io::Result<String>;

/// Why a compose file could not be read.
#[derive(Debug, thiserror::Error)]
pub enum ComposeError {
    /// A file could not be read.
    #[error("cannot read {}: {source}", .file.display())]
    Read {
        /// The file.
        file: PathBuf,
        /// Why not.
        source: io::Error,
    },
    /// A file is not YAML.
    #[error("{} is not YAML: {source}", .file.display())]
    Yaml {
        /// The file.
        file: PathBuf,
        /// What the parser said.
        source: serde_norway::Error,
    },
    /// A file is YAML, but not shaped like a compose file.
    #[error("{}: {what}", .file.display())]
    Shape {
        /// The file.
        file: PathBuf,
        /// What is wrong.
        what: String,
    },
    /// A service that is named is not in the file.
    #[error("{} has no service `{service}`", .file.display())]
    NoService {
        /// The file that lacks it.
        file: PathBuf,
        /// The service.
        service: String,
    },
    /// Services that extend each other in a circle.
    #[error("`extends` goes in a circle through service `{service}`")]
    ExtendsLoop {
        /// A service on the circle.
        service: String,
    },
}

/// What wrq needs to know of one service, `extends` resolved.
#[derive(Debug, Clone, Default)]
struct Service {
    build: bool,
    image: bool,
    /// Whether Compose gives this service elevated container privileges.
    privileged: bool,
    /// The services that must be started with it: `depends_on`, `links` and `volumes_from`.
    depends_on: BTreeSet<String>,
    /// The service it joins through `network_mode`, `ipc` or `pid`, by setting; none when the
    /// setting is not a `service:` value. A setting of the extending service replaces the extended one's.
    joins: BTreeMap<&'static str, Option<String>>,
    /// Its volume mounts, by target, and its service-level tmpfs entries.
    mounts: BTreeMap<String, Mount>,
    tmpfs: BTreeSet<String>,
}

/// A mount of a service, as far as wrq can tell from the text.
#[derive(Debug, Clone)]
enum Mount {
    /// A bind mount of a host path, normalised.
    Bind(PathBuf),
    /// A bind mount, or a volume, whose source has to be interpolated (it holds `$`) or expanded
    /// (it begins with `~`) before anyone can tell what it is or where it is.
    Unresolved(String),
    /// A volume with no name: Compose creates one for the project, and nothing labels it. Its
    /// settings in the long form, with the target.
    Anonymous(Mapping),
    /// The size of a long-form tmpfs volume mount, if declared.
    Tmpfs(Option<Value>),
    /// An interpolated mount type may resolve to tmpfs.
    VariableType,
    /// A named volume or anything else that is not a path of the host.
    Other,
}

/// What is wrong with a mount of a service a job starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountProblem {
    /// A bind mount of a path of the job tree.
    InTree(PathBuf),
    /// A source that cannot be resolved from the text, so it cannot be checked.
    Unresolved(String),
}

/// A volume with no name that a service mounts: Compose creates it with the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnonymousMount<'a> {
    /// The service.
    pub service: &'a str,
    /// The mount as the long form of a volume spells it, with the `target` and what else the file gives.
    pub mount: &'a Mapping,
}

/// A compose file, read for what a job's limits and checks need.
#[derive(Debug, Clone)]
pub struct Compose {
    /// The job tree root: the directory the project is unpacked into on the host.
    root: PathBuf,
    file: PathBuf,
    services: BTreeMap<String, Service>,
    volumes: Vec<String>,
    networks: Vec<String>,
    /// Every volume the file declares, `external` or not.
    declared_volumes: BTreeSet<String>,
    /// Whether the file declares the `default` network itself, `external` or not.
    default_network_declared: bool,
}

impl Compose {
    /// Read `file`, a path from the job tree root `root`, and every file it extends, through `read`.
    pub fn load(root: &Path, file: &Path, read: Reader) -> Result<Self, ComposeError> {
        let path = normalize(&root.join(file));
        let doc = parse(&path, read)?;
        let mut services = BTreeMap::new();
        for name in keys(&path, &doc, "services")? {
            let service = resolve(&path, &doc, &name, read, &mut Vec::new())?;
            services.insert(name, service);
        }
        let default_network_declared = section(&path, &doc, "networks")?
            .iter()
            .any(|(name, _)| *name == "default");
        Ok(Self {
            root: root.to_path_buf(),
            default_network_declared,
            declared_volumes: keys(&path, &doc, "volumes")?.into_iter().collect(),
            volumes: created(&path, &doc, "volumes")?,
            networks: created(&path, &doc, "networks")?,
            file: path,
            services,
        })
    }

    /// The names of the file's services, in order.
    pub fn services(&self) -> impl Iterator<Item = &str> {
        self.services.keys().map(String::as_str)
    }

    /// Whether the resolved service declares a build.
    pub fn builds(&self, name: &str) -> bool {
        self.services.get(name).is_some_and(|service| service.build)
    }

    /// Whether the resolved service names an image.
    pub fn names_image(&self, name: &str) -> bool {
        self.services.get(name).is_some_and(|service| service.image)
    }

    /// Privileged services started with `service`, including inherited privilege and sidecars.
    pub fn privileged_services(&self, service: &str) -> Result<BTreeSet<String>, ComposeError> {
        Ok(self
            .started_by(service)?
            .into_iter()
            .filter(|name| {
                self.services
                    .get(name)
                    .is_some_and(|service| service.privileged)
            })
            .collect())
    }

    /// The volumes the project creates and removes: the declared ones that are not `external`.
    pub fn created_volumes(&self) -> &[String] {
        &self.volumes
    }

    /// The networks the project creates and removes: the declared ones that are not `external`.
    pub fn created_networks(&self) -> &[String] {
        &self.networks
    }

    /// Whether the file declares a volume of that name, `external` or not.
    pub fn declares_volume(&self, name: &str) -> bool {
        self.declared_volumes.contains(name)
    }

    /// The compose volume keys accepted in a job file, including external volumes.
    pub fn declared_volumes(&self) -> impl Iterator<Item = &str> {
        self.declared_volumes.iter().map(String::as_str)
    }

    /// The networks the project creates that wrq labels: the declared ones that are not `external`,
    /// and the `default` one unless the file declares it, which an `external` one is.
    pub fn labelled_networks(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.networks.iter().map(String::as_str).collect();
        if !self.default_network_declared {
            names.push("default");
            names.sort_unstable();
        }
        names
    }

    /// The services that starting `service` starts: itself and what it needs, through `depends_on`,
    /// `links`, `volumes_from` and a `service:` value of `network_mode`, `ipc` or `pid`.
    pub fn started_by(&self, service: &str) -> Result<BTreeSet<String>, ComposeError> {
        let mut started = BTreeSet::new();
        let mut pending = vec![service.to_owned()];
        while let Some(name) = pending.pop() {
            if started.contains(&name) {
                continue;
            }
            let found = self.service(&name)?;
            pending.extend(found.depends_on.iter().cloned());
            pending.extend(found.joins.values().flatten().cloned());
            started.insert(name);
        }
        Ok(started)
    }

    fn service(&self, name: &str) -> Result<&Service, ComposeError> {
        self.services
            .get(name)
            .ok_or_else(|| ComposeError::NoService {
                file: self.file.clone(),
                service: name.to_owned(),
            })
    }

    /// The first mount among `services` that cannot be allowed, as the service that has it and what
    /// is wrong: a bind mount of a path of the job tree, or a source that is not a path as written, so
    /// that nobody can say where it points. Only the mounts a service ends up with count: one that
    /// replaces an extended service's mount at the same target hides it.
    pub fn mount_problem(&self, services: &BTreeSet<String>) -> Option<(&str, MountProblem)> {
        services.iter().find_map(|name| {
            let (name, service) = self.services.get_key_value(name)?;
            let problem = service.mounts.values().find_map(|mount| match mount {
                Mount::Bind(path) if path.starts_with(&self.root) => {
                    Some(MountProblem::InTree(path.clone()))
                }
                Mount::Unresolved(source) => Some(MountProblem::Unresolved(source.clone())),
                _ => None,
            })?;
            Some((name.as_str(), problem))
        })
    }

    /// Sum the explicit tmpfs sizes of the services the job starts, in bytes.
    pub fn tmpfs_bytes(&self, service: &str) -> Result<u64, ComposeError> {
        let mut total = 0_u64;
        for name in self.started_by(service)? {
            let service = self.service(&name)?;
            let short = service.tmpfs.iter().map(|entry| {
                let (target, options) = entry.split_once(':').unwrap_or((entry, ""));
                (target, short_tmpfs_size(entry, options))
            });
            let long = service
                .mounts
                .iter()
                .filter_map(|(target, mount)| match mount {
                    Mount::Tmpfs(size) => {
                        Some((target.as_str(), size.as_ref().and_then(long_tmpfs_size)))
                    }
                    Mount::VariableType => Some((target.as_str(), None)),
                    _ => None,
                });
            for (target, bytes) in short.chain(long) {
                let bytes = bytes.filter(|&bytes| bytes > 0).ok_or_else(|| {
                    shape(&self.file, format!("service `{name}` tmpfs at `{target}` needs a positive literal size= (or tmpfs.size in long form); mount types must also be literal"))
                })?;
                total = total
                    .checked_add(bytes)
                    .ok_or_else(|| shape(&self.file, "total tmpfs size is too large"))?;
            }
        }
        Ok(total)
    }

    /// The volumes with no name that `services` mount, by service and then target.
    pub fn anonymous_mounts(&self, services: &BTreeSet<String>) -> Vec<AnonymousMount<'_>> {
        services
            .iter()
            .filter_map(|name| self.services.get_key_value(name))
            .flat_map(|(name, service)| {
                service.mounts.values().filter_map(|mount| match mount {
                    Mount::Anonymous(mount) => Some(AnonymousMount {
                        service: name.as_str(),
                        mount,
                    }),
                    _ => None,
                })
            })
            .collect()
    }
}

fn parse(path: &Path, read: Reader) -> Result<Value, ComposeError> {
    let text = read(path).map_err(|source| ComposeError::Read {
        file: path.to_path_buf(),
        source,
    })?;
    let mut doc: Value = serde_norway::from_str(&text).map_err(|source| ComposeError::Yaml {
        file: path.to_path_buf(),
        source,
    })?;
    doc.apply_merge().map_err(|source| ComposeError::Yaml {
        file: path.to_path_buf(),
        source,
    })?;
    if doc.get("include").is_some() {
        return Err(shape(path, "`include` is not supported: declare services and volumes in the job's compose file so their resources and mounts can be validated"));
    }
    if doc.is_mapping() || doc.is_null() {
        Ok(doc)
    } else {
        Err(shape(path, "the file is not a mapping"))
    }
}

fn shape(file: &Path, what: impl Into<String>) -> ComposeError {
    ComposeError::Shape {
        file: file.to_path_buf(),
        what: what.into(),
    }
}

/// Collapse `.` and `..` without touching the disk; `..` at the root stays at the root.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// The section `name` of the document as a mapping; a missing or empty section is an empty mapping.
fn section<'a>(
    path: &Path,
    doc: &'a Value,
    name: &str,
) -> Result<Vec<(&'a str, &'a Value)>, ComposeError> {
    match doc.get(name) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Mapping(entries)) => entries
            .iter()
            .map(|(key, value)| {
                key.as_str()
                    .map(|key| (key, value))
                    .ok_or_else(|| shape(path, format!("a key of `{name}` is not a string")))
            })
            .collect(),
        Some(_) => Err(shape(path, format!("`{name}` is not a mapping"))),
    }
}

fn keys(path: &Path, doc: &Value, name: &str) -> Result<Vec<String>, ComposeError> {
    Ok(section(path, doc, name)?
        .into_iter()
        .map(|(key, _)| key.to_owned())
        .collect())
}

/// The volumes or networks the project creates: those declared and not `external`, in order of name.
fn created(path: &Path, doc: &Value, name: &str) -> Result<Vec<String>, ComposeError> {
    let mut names = Vec::new();
    for (key, value) in section(path, doc, name)? {
        let external = match value {
            Value::Null => false,
            Value::Mapping(entries) => entries
                .get("external")
                .is_some_and(|external| external.as_bool().unwrap_or(external.is_mapping())),
            _ => return Err(shape(path, format!("`{name}.{key}` is not a mapping"))),
        };
        if !external {
            names.push(key.to_owned());
        }
    }
    names.sort();
    Ok(names)
}

/// A service of the file at `path`, with what it extends added in.
fn resolve(
    path: &Path,
    doc: &Value,
    name: &str,
    read: Reader,
    stack: &mut Vec<(PathBuf, String)>,
) -> Result<Service, ComposeError> {
    let key = (path.to_path_buf(), name.to_owned());
    if stack.contains(&key) {
        return Err(ComposeError::ExtendsLoop {
            service: name.to_owned(),
        });
    }
    let definition = doc
        .get("services")
        .and_then(|services| services.get(name))
        .ok_or_else(|| ComposeError::NoService {
            file: path.to_path_buf(),
            service: name.to_owned(),
        })?;
    if !definition.is_mapping() && !definition.is_null() {
        return Err(shape(path, format!("service `{name}` is not a mapping")));
    }
    if definition.get("<<").is_some() {
        return Err(shape(
            path,
            format!("service `{name}` has nested YAML merge keys: use `extends` instead"),
        ));
    }
    let mut service = match extends(path, name, definition)? {
        None => Service::default(),
        Some((file, parent)) => {
            stack.push(key);
            let resolved = match file {
                None => resolve(path, doc, &parent, read, stack),
                Some(file) => {
                    let other = parse(&file, read)?;
                    resolve(&file, &other, &parent, read, stack)
                }
            };
            stack.pop();
            resolved?
        }
    };
    if let Some(build) = definition.get("build") {
        service.build = !build.is_null();
    }
    if let Some(image) = definition.get("image") {
        service.image = !image.is_null();
    }
    service
        .depends_on
        .extend(depends_on(path, name, definition)?);
    service.joins.extend(joins(path, name, definition)?);
    service.mounts.extend(mounts(path, name, definition)?);
    if let Some(Value::String(entry)) = definition.get("tmpfs") {
        service.tmpfs.insert(entry.clone());
    } else {
        service.tmpfs.extend(
            string_list(path, name, definition, "tmpfs")?
                .into_iter()
                .map(str::to_owned),
        );
    }
    if let Some(value) = definition.get("privileged") {
        service.privileged = value.as_bool().ok_or_else(|| {
            shape(
                path,
                format!("service `{name}` privileged must be a literal boolean"),
            )
        })?;
    }
    Ok(service)
}

/// What a service extends: the service, and the file when it is not this one.
fn extends(
    path: &Path,
    name: &str,
    definition: &Value,
) -> Result<Option<(Option<PathBuf>, String)>, ComposeError> {
    let bad = || {
        shape(path, format!("`extends` of service `{name}` is neither a service name nor a mapping with `service`"))
    };
    let literal = |value: &str| {
        if value.contains('$') {
            return Err(shape(
                path,
                format!("`extends` of service `{name}` must use literal file and service names; interpolation is not supported"),
            ));
        }
        Ok(())
    };
    match definition.get("extends") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(service)) => {
            literal(service)?;
            Ok(Some((None, service.clone())))
        }
        Some(Value::Mapping(entries)) => {
            let service = entries
                .get("service")
                .and_then(Value::as_str)
                .ok_or_else(bad)?;
            literal(service)?;
            let file = match entries.get("file") {
                None => None,
                Some(file) => {
                    let file = file.as_str().ok_or_else(bad)?;
                    literal(file)?;
                    Some(normalize(&declaring_dir(path).join(file)))
                }
            };
            Ok(Some((file, service.to_owned())))
        }
        Some(_) => Err(bad()),
    }
}

/// The services `name` needs started: its `depends_on`, `links` and `volumes_from`.
fn depends_on(path: &Path, name: &str, definition: &Value) -> Result<Vec<String>, ComposeError> {
    let bad = || {
        shape(
            path,
            format!("`depends_on` of service `{name}` is neither a list of names nor a mapping"),
        )
    };
    let mut needed: Vec<String> = match definition.get("depends_on") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Sequence(names)) => names
            .iter()
            .map(|item| item.as_str().map(str::to_owned).ok_or_else(bad))
            .collect::<Result<_, _>>()?,
        Some(Value::Mapping(entries)) => entries
            .keys()
            .map(|key| key.as_str().map(str::to_owned).ok_or_else(bad))
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(bad()),
    };
    // `links` entries are `service` or `service:alias`; `volumes_from` entries are `service` or
    // `service:ro`, or `container:name` for a container that is not a service of the file. A service
    // may itself be called `container`.
    for entry in string_list(path, name, definition, "links")? {
        needed.push(first_part(entry).to_owned());
    }
    for entry in string_list(path, name, definition, "volumes_from")? {
        if !entry.starts_with("container:") {
            needed.push(first_part(entry).to_owned());
        }
    }
    Ok(needed)
}

fn first_part(entry: &str) -> &str {
    entry.split(':').next().unwrap_or_default()
}

fn string_list<'a>(
    path: &Path,
    name: &str,
    definition: &'a Value,
    key: &str,
) -> Result<Vec<&'a str>, ComposeError> {
    match definition.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Sequence(items)) => items
            .iter()
            .map(|item| {
                item.as_str().ok_or_else(|| {
                    shape(
                        path,
                        format!("`{key}` of service `{name}` has an entry that is not a string"),
                    )
                })
            })
            .collect(),
        Some(_) => Err(shape(
            path,
            format!("`{key}` of service `{name}` is not a list"),
        )),
    }
}

/// The settings that make a service join another's namespace, each with the service it names.
fn joins(
    path: &Path,
    name: &str,
    definition: &Value,
) -> Result<BTreeMap<&'static str, Option<String>>, ComposeError> {
    let mut joins = BTreeMap::new();
    for key in ["network_mode", "ipc", "pid"] {
        match definition.get(key) {
            None | Some(Value::Null) => {}
            Some(Value::String(value)) => {
                joins.insert(key, value.strip_prefix("service:").map(str::to_owned));
            }
            Some(_) => {
                return Err(shape(
                    path,
                    format!("`{key}` of service `{name}` is not a string"),
                ))
            }
        }
    }
    Ok(joins)
}

/// The mounts of a service, by target.
fn mounts(
    path: &Path,
    name: &str,
    definition: &Value,
) -> Result<BTreeMap<String, Mount>, ComposeError> {
    let bad = |what: &str| shape(path, format!("a volume of service `{name}` is {what}"));
    let dir = declaring_dir(path);
    let mut mounts = BTreeMap::new();
    let volumes = match definition.get("volumes") {
        None | Some(Value::Null) => return Ok(mounts),
        Some(Value::Sequence(volumes)) => volumes,
        Some(_) => {
            return Err(shape(
                path,
                format!("`volumes` of service `{name}` is not a list"),
            ))
        }
    };
    for volume in volumes {
        let (target, mount) = match volume {
            Value::String(short) => short_mount(short, dir),
            Value::Mapping(long) => long_mount(long, dir, &bad)?,
            _ => return Err(bad("neither a string nor a mapping")),
        };
        mounts.insert(target, mount);
    }
    Ok(mounts)
}

/// `target`, `source:target` or `source:target:mode`.
fn short_mount(text: &str, dir: &Path) -> (String, Mount) {
    let mut parts = split_outside_braces(text).into_iter();
    let first = parts.next().unwrap_or_default();
    let Some(target) = parts.next() else {
        let mount = Mapping::from_iter([(Value::from("target"), Value::from(first))]);
        return (first.to_owned(), Mount::Anonymous(mount));
    };
    // In the short form a path starts with `.` or `/`, and anything else is a volume's name.
    let mount = if unresolved(first) {
        Mount::Unresolved(first.to_owned())
    } else if first.starts_with(['.', '/']) {
        Mount::Bind(normalize(&dir.join(first)))
    } else {
        Mount::Other
    };
    (target.to_owned(), mount)
}

/// `text` split at each `:` that is not inside braces, so that `${TREE:-.}` stays whole.
fn split_outside_braces(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0_u32;
    let mut start = 0;
    for (at, c) in text.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => depth = depth.saturating_sub(1),
            ':' if depth == 0 => {
                parts.push(text.split_at(at).0.split_at(start).1);
                start = at + 1;
            }
            _ => {}
        }
    }
    parts.push(text.split_at(start).1);
    parts
}

/// A mapping with `type`, `source` and `target`; the type says what the source is.
fn long_mount(
    long: &Mapping,
    dir: &Path,
    bad: &dyn Fn(&str) -> ComposeError,
) -> Result<(String, Mount), ComposeError> {
    let target = long
        .get("target")
        .and_then(Value::as_str)
        .ok_or_else(|| bad("a mount with no `target`"))?;
    let source = long.get("source").and_then(Value::as_str);
    let mount = match long.get("type").and_then(Value::as_str) {
        Some("bind") => {
            let source = source.ok_or_else(|| bad("a bind mount with no `source`"))?;
            if unresolved(source) {
                Mount::Unresolved(source.to_owned())
            } else {
                Mount::Bind(normalize(&dir.join(source)))
            }
        }
        Some("volume") if source.is_none_or(str::is_empty) => Mount::Anonymous(long.clone()),
        Some("tmpfs") => Mount::Tmpfs(long.get("tmpfs").and_then(|v| v.get("size")).cloned()),
        Some(kind) if kind.contains('$') => Mount::VariableType,
        _ => Mount::Other,
    };
    Ok((target.to_owned(), mount))
}

/// The kernel's tmpfs `size=` takes bytes or a binary k/m/g suffix. A percentage
/// or a duplicate size option does not give wrq a single bound on the mount.
fn short_tmpfs_size(entry: &str, options: &str) -> Option<u64> {
    if entry.contains('$') {
        return None;
    }
    let mut size = None;
    for option in options.split(',') {
        if let Some(value) = option.strip_prefix("size=") {
            if size.replace(value).is_some() {
                return None;
            }
        } else if option.starts_with("nr_blocks=") {
            return None;
        }
    }
    let size = size?;
    match size.as_bytes().last()? {
        b'k' | b'K' | b'm' | b'M' | b'g' | b'G' => {
            size.parse::<crate::Memory>().ok().map(crate::Memory::bytes)
        }
        _ => size.parse().ok(),
    }
}

fn long_tmpfs_size(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| {
        let text = value.as_str()?;
        text.parse()
            .ok()
            .or_else(|| text.parse::<crate::Memory>().ok().map(crate::Memory::bytes))
    })
}

/// Whether a source can only be told by interpolating or expanding it.
fn unresolved(source: &str) -> bool {
    source.contains('$') || source.starts_with('~')
}

/// The directory relative paths of the file at `path` are read from.
fn declaring_dir(path: &Path) -> &Path {
    path.parent().unwrap_or(path)
}
