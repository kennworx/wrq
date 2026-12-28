//! Strictly parses restricted Compose documents and rejects unsafe YAML syntax.
//! Scans YAML tokens and uses strict visitors to reject undeclared fields and shapes.

use super::{
    de, fmt, BTreeMap, BTreeSet, Deserialize, Deserializer, MapAccess, RestrictedRefusal,
    SeqAccess, Visitor, MAX_RESTRICTED_COMPOSE_BYTES,
};

pub(super) struct ParsedCompose {
    pub(super) image: String,
    pub(super) command: Vec<String>,
    pub(super) environment: BTreeMap<String, String>,
    pub(super) declared_volumes: BTreeSet<String>,
    pub(super) mounts: Vec<RawScratchMount>,
}

pub(super) struct RawScratchMount {
    pub(super) kind: String,
    pub(super) source: String,
    pub(super) target: String,
}

/// Strictly parse raw Compose YAML bytes as data (no anchors, aliases, merges, explicit tags,
/// duplicate keys, multi-doc streams, or unknown fields).
pub(super) fn parse_restricted_compose(
    raw: &[u8],
) -> std::result::Result<ParsedCompose, RestrictedRefusal> {
    if raw.is_empty() {
        return Err(RestrictedRefusal::new("compose", "document is empty"));
    }
    if raw.len() > MAX_RESTRICTED_COMPOSE_BYTES {
        return Err(RestrictedRefusal::new(
            "compose",
            "document exceeds maximum allowed size",
        ));
    }
    let text = std::str::from_utf8(raw)
        .map_err(|_| RestrictedRefusal::new("compose", "document must be valid UTF-8"))?;
    scan_yaml_safety(text)?;
    let de = serde_norway::Deserializer::from_str(text);
    RootCompose::deserialize(de).map_err(|err| parse_error_to_refusal(&err))
}

const REFUSAL_PREFIX: &str = "\x1fWRQ_REFUSAL\x1f";

fn custom_refusal<E: de::Error>(field: impl fmt::Display, rule: &str) -> E {
    E::custom(format!("{REFUSAL_PREFIX}{field}||{rule}"))
}

fn parse_error_to_refusal(err: &serde_norway::Error) -> RestrictedRefusal {
    let msg = err.to_string();
    if let Some((_, rest)) = msg.split_once(REFUSAL_PREFIX) {
        if let Some((field, rule)) = rest.split_once("||") {
            // Strip any trailing location suffix appended by serde_norway after our marker.
            let clean_rule = rule.split(" at line ").next().unwrap_or(rule).trim();
            return RestrictedRefusal::new(field.trim(), clean_rule);
        }
    }
    let line = err.location().map_or(0, |l| l.line());
    let loc = format!("compose:line {line}");
    RestrictedRefusal::new(loc, "invalid restricted Compose YAML")
}

pub(super) fn safe_field(parent: &str, key: &str) -> String {
    let valid_key = !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'));
    if valid_key {
        if parent.is_empty() {
            key.to_owned()
        } else {
            format!("{parent}.{key}")
        }
    } else if parent.is_empty() {
        "compose".to_owned()
    } else {
        parent.to_owned()
    }
}

fn is_doc_marker(trimmed: &str, marker: &str) -> bool {
    trimmed == marker
        || trimmed
            .strip_prefix(marker)
            .is_some_and(|rest| rest.starts_with([' ', '\t']))
}

#[derive(Default)]
struct YamlScanState {
    flow_depth: usize,
    can_start_quote: bool,
    after_json_node: bool,
}

impl YamlScanState {
    fn new() -> Self {
        Self {
            flow_depth: 0,
            can_start_quote: true,
            after_json_node: false,
        }
    }

    fn begin_line(&mut self) {
        if self.flow_depth == 0 {
            self.can_start_quote = true;
            self.after_json_node = false;
        }
    }
}

/// Pre-parse scanner rejecting control chars (including bare CR), multi-document streams,
/// multi-line quoted scalars, and unquoted YAML anchors, aliases, explicit tags, or merge keys
/// before `serde_norway` decodes the single document.
fn scan_yaml_safety(text: &str) -> std::result::Result<(), RestrictedRefusal> {
    let mut seen_content = false;
    let mut seen_doc_end = false;
    let mut state = YamlScanState::new();
    for (idx, line) in text.lines().enumerate() {
        let line_no = idx + 1;
        if line.chars().any(|c| {
            (c.is_control() && c != '\t') || matches!(c, '\u{2028}' | '\u{2029}' | '\u{FEFF}')
        }) {
            return Err(RestrictedRefusal::new(
                format!("compose:line {line_no}"),
                "control characters are not allowed",
            ));
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if seen_doc_end {
            return Err(RestrictedRefusal::new(
                format!("compose:line {line_no}"),
                "multiple YAML documents are not allowed",
            ));
        }
        if is_doc_marker(trimmed, "---") {
            if seen_content {
                return Err(RestrictedRefusal::new(
                    format!("compose:line {line_no}"),
                    "multiple YAML documents are not allowed",
                ));
            }
            seen_content = true;
            let rest = trimmed.strip_prefix("---").unwrap_or("");
            scan_line_tokens(rest, line_no, &mut state)?;
            continue;
        }
        if is_doc_marker(trimmed, "...") {
            let rest = trimmed.strip_prefix("...").unwrap_or("").trim();
            if !rest.is_empty() && !rest.starts_with('#') {
                return Err(RestrictedRefusal::new(
                    format!("compose:line {line_no}"),
                    "unexpected content after document end marker",
                ));
            }
            seen_doc_end = true;
            continue;
        }
        seen_content = true;
        scan_line_tokens(line, line_no, &mut state)?;
    }
    Ok(())
}

fn scan_line_tokens(
    line: &str,
    line_no: usize,
    state: &mut YamlScanState,
) -> std::result::Result<(), RestrictedRefusal> {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    state.begin_line();
    while i < bytes.len() {
        let b = bytes[i];
        if in_single {
            if b == b'\'' {
                if bytes.get(i + 1) == Some(&b'\'') {
                    i += 2;
                    continue;
                }
                in_single = false;
                state.can_start_quote = false;
                state.after_json_node = true;
            }
            i += 1;
            continue;
        }
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
                state.can_start_quote = false;
                state.after_json_node = true;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' if state.can_start_quote => {
                in_single = true;
                state.after_json_node = false;
            }
            b'"' if state.can_start_quote => {
                in_double = true;
                state.after_json_node = false;
            }
            b' ' | b'\t' => {}
            b'[' | b'{' if state.can_start_quote => {
                state.flow_depth = state.flow_depth.saturating_add(1);
                state.can_start_quote = true;
                state.after_json_node = false;
            }
            b']' | b'}' if state.flow_depth > 0 => {
                state.flow_depth -= 1;
                state.can_start_quote = false;
                state.after_json_node = true;
            }
            b',' if state.flow_depth > 0 => {
                state.can_start_quote = true;
                state.after_json_node = false;
            }
            b':' if state.after_json_node
                || bytes.get(i + 1).is_none_or(|next| {
                    matches!(next, b' ' | b'\t')
                        || (state.flow_depth > 0 && matches!(next, b',' | b']' | b'}'))
                }) =>
            {
                state.can_start_quote = true;
                state.after_json_node = false;
            }
            b'-' | b'?'
                if state.can_start_quote
                    && bytes
                        .get(i + 1)
                        .is_none_or(|next| matches!(next, b' ' | b'\t')) =>
            {
                state.after_json_node = false;
            }
            b'#' if i == 0 || bytes[i - 1].is_ascii_whitespace() => break,
            b'&' if is_token_start(bytes, i) => {
                return Err(RestrictedRefusal::new(
                    format!("compose:line {line_no}"),
                    "YAML anchors are not allowed",
                ));
            }
            b'*' if is_token_start(bytes, i) => {
                return Err(RestrictedRefusal::new(
                    format!("compose:line {line_no}"),
                    "YAML aliases are not allowed",
                ));
            }
            b'!' if is_token_start(bytes, i) => {
                return Err(RestrictedRefusal::new(
                    format!("compose:line {line_no}"),
                    "YAML explicit tags are not allowed",
                ));
            }
            b'<' if is_token_start(bytes, i) && bytes.get(i + 1) == Some(&b'<') => {
                return Err(RestrictedRefusal::new(
                    format!("compose:line {line_no}"),
                    "YAML merge keys are not allowed",
                ));
            }
            _ => {
                state.can_start_quote = false;
                state.after_json_node = false;
            }
        }
        i += 1;
    }
    if in_single || in_double {
        return Err(RestrictedRefusal::new(
            format!("compose:line {line_no}"),
            "multi-line quoted strings are not allowed",
        ));
    }
    Ok(())
}

fn is_token_start(bytes: &[u8], i: usize) -> bool {
    i == 0
        || matches!(
            bytes[i - 1],
            b' ' | b'\t' | b':' | b'-' | b'[' | b'{' | b','
        )
}

struct RootCompose;

impl RootCompose {
    fn deserialize<'de, D>(deserializer: D) -> std::result::Result<ParsedCompose, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct RootVisitor;
        impl<'de> Visitor<'de> for RootVisitor {
            type Value = ParsedCompose;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("restricted compose mapping")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut seen = BTreeSet::new();
                let mut job: Option<ParsedJobService> = None;
                let mut declared_volumes: Option<BTreeSet<String>> = None;
                while let Some(key) = map.next_key::<String>()? {
                    if !seen.insert(key.clone()) {
                        return Err(custom_refusal(safe_field("", &key), "duplicate key"));
                    }
                    match key.as_str() {
                        "services" => job = Some(map.next_value::<ServicesWrapper>()?.0),
                        "volumes" => {
                            declared_volumes = Some(map.next_value::<TopVolumesWrapper>()?.0);
                        }
                        other => {
                            return Err(custom_refusal(
                                safe_field("", other),
                                "field not allowed for a peer job",
                            ));
                        }
                    }
                }
                let job = job.ok_or_else(|| {
                    custom_refusal("services", "missing required services.job definition")
                })?;
                Ok(ParsedCompose {
                    image: job.image,
                    command: job.command,
                    environment: job.environment,
                    declared_volumes: declared_volumes.unwrap_or_default(),
                    mounts: job.mounts,
                })
            }
        }
        deserializer.deserialize_map(RootVisitor)
    }
}

struct ServicesWrapper(ParsedJobService);

impl<'de> Deserialize<'de> for ServicesWrapper {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ServicesVisitor;
        impl<'de> Visitor<'de> for ServicesVisitor {
            type Value = ServicesWrapper;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("services mapping with single job service")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut seen = BTreeSet::new();
                let mut job: Option<ParsedJobService> = None;
                while let Some(key) = map.next_key::<String>()? {
                    if !seen.insert(key.clone()) {
                        return Err(custom_refusal(
                            safe_field("services", &key),
                            "duplicate key",
                        ));
                    }
                    if key != "job" {
                        return Err(custom_refusal(
                            safe_field("services", &key),
                            "only a single service named job is allowed",
                        ));
                    }
                    job = Some(map.next_value::<ParsedJobService>()?);
                }
                let job = job.ok_or_else(|| {
                    custom_refusal("services.job", "missing required job service")
                })?;
                Ok(ServicesWrapper(job))
            }
        }
        deserializer.deserialize_map(ServicesVisitor)
    }
}

struct ParsedJobService {
    image: String,
    command: Vec<String>,
    environment: BTreeMap<String, String>,
    mounts: Vec<RawScratchMount>,
}

impl<'de> Deserialize<'de> for ParsedJobService {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct JobVisitor;
        impl<'de> Visitor<'de> for JobVisitor {
            type Value = ParsedJobService;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("services.job mapping")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut seen = BTreeSet::new();
                let mut image: Option<String> = None;
                let mut command: Option<Vec<String>> = None;
                let mut environment: Option<BTreeMap<String, String>> = None;
                let mut mounts: Option<Vec<RawScratchMount>> = None;
                while let Some(key) = map.next_key::<String>()? {
                    if !seen.insert(key.clone()) {
                        return Err(custom_refusal(
                            safe_field("services.job", &key),
                            "duplicate key",
                        ));
                    }
                    match key.as_str() {
                        "image" => image = Some(map.next_value::<StrictString>()?.0),
                        "command" => command = Some(map.next_value::<StrictStringVec>()?.0),
                        "environment" => {
                            environment = Some(map.next_value::<StrictEnvMap>()?.0);
                        }
                        "volumes" => mounts = Some(map.next_value::<MountSeq>()?.0),
                        other => {
                            return Err(custom_refusal(
                                safe_field("services.job", other),
                                "field not allowed for a peer job",
                            ));
                        }
                    }
                }
                let image = image.ok_or_else(|| {
                    custom_refusal("services.job.image", "missing required image")
                })?;
                let command = command.ok_or_else(|| {
                    custom_refusal("services.job.command", "missing required command")
                })?;
                Ok(ParsedJobService {
                    image,
                    command,
                    environment: environment.unwrap_or_default(),
                    mounts: mounts.unwrap_or_default(),
                })
            }
        }
        deserializer.deserialize_map(JobVisitor)
    }
}

struct StrictString(String);

impl<'de> Deserialize<'de> for StrictString {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct StrVisitor;
        impl Visitor<'_> for StrVisitor {
            type Value = StrictString;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("literal string")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                if v.chars().any(char::is_control) {
                    return Err(custom_refusal(
                        "compose",
                        "control characters are not allowed in string values",
                    ));
                }
                Ok(StrictString(v.to_owned()))
            }
        }
        deserializer.deserialize_any(StrVisitor)
    }
}

struct StrictStringVec(Vec<String>);

impl<'de> Deserialize<'de> for StrictStringVec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct VecVisitor;
        impl<'de> Visitor<'de> for VecVisitor {
            type Value = StrictStringVec;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("list of literal strings")
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<StrictString>()? {
                    out.push(item.0);
                }
                Ok(StrictStringVec(out))
            }
        }
        deserializer.deserialize_seq(VecVisitor)
    }
}

struct StrictEnvMap(BTreeMap<String, String>);

impl<'de> Deserialize<'de> for StrictEnvMap {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct EnvVisitor;
        impl<'de> Visitor<'de> for EnvVisitor {
            type Value = StrictEnvMap;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("environment string-to-string mapping")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = BTreeMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    if out.contains_key(&key) {
                        return Err(custom_refusal(
                            safe_field("services.job.environment", &key),
                            "duplicate key",
                        ));
                    }
                    let val = map.next_value::<StrictString>()?.0;
                    out.insert(key, val);
                }
                Ok(StrictEnvMap(out))
            }
        }
        deserializer.deserialize_map(EnvVisitor)
    }
}

struct TopVolumesWrapper(BTreeSet<String>);

impl<'de> Deserialize<'de> for TopVolumesWrapper {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct TopVolVisitor;
        impl<'de> Visitor<'de> for TopVolVisitor {
            type Value = TopVolumesWrapper;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("top-level volumes mapping of empty declarations")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = BTreeSet::new();
                while let Some(key) = map.next_key::<String>()? {
                    if !out.insert(key.clone()) {
                        return Err(custom_refusal(safe_field("volumes", &key), "duplicate key"));
                    }
                    let _empty = map.next_value::<EmptyMapOnly>()?;
                }
                Ok(TopVolumesWrapper(out))
            }
        }
        deserializer.deserialize_map(TopVolVisitor)
    }
}

struct EmptyMapOnly;

impl<'de> Deserialize<'de> for EmptyMapOnly {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct EmptyVisitor;
        impl<'de> Visitor<'de> for EmptyVisitor {
            type Value = EmptyMapOnly;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("empty volume declaration {}")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                if map.next_key::<String>()?.is_some() {
                    return Err(custom_refusal(
                        "volumes",
                        "top-level volume declaration must be empty ({})",
                    ));
                }
                Ok(EmptyMapOnly)
            }
        }
        deserializer.deserialize_map(EmptyVisitor)
    }
}

struct MountSeq(Vec<RawScratchMount>);

impl<'de> Deserialize<'de> for MountSeq {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct MountSeqVisitor;
        impl<'de> Visitor<'de> for MountSeqVisitor {
            type Value = MountSeq;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("list of long-form volume mounts")
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut out = Vec::new();
                while let Some(item) = seq.next_element::<RawScratchMount>()? {
                    out.push(item);
                }
                Ok(MountSeq(out))
            }
        }
        deserializer.deserialize_seq(MountSeqVisitor)
    }
}

impl<'de> Deserialize<'de> for RawScratchMount {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct MountVisitor;
        impl<'de> Visitor<'de> for MountVisitor {
            type Value = RawScratchMount;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("long-form volume mount mapping")
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut seen = BTreeSet::new();
                let mut kind: Option<String> = None;
                let mut source: Option<String> = None;
                let mut target: Option<String> = None;
                while let Some(key) = map.next_key::<String>()? {
                    if !seen.insert(key.clone()) {
                        return Err(custom_refusal(
                            safe_field("services.job.volumes", &key),
                            "duplicate key",
                        ));
                    }
                    match key.as_str() {
                        "type" => kind = Some(map.next_value::<StrictString>()?.0),
                        "source" => source = Some(map.next_value::<StrictString>()?.0),
                        "target" => target = Some(map.next_value::<StrictString>()?.0),
                        other => {
                            return Err(custom_refusal(
                                safe_field("services.job.volumes", other),
                                "field not allowed for a peer job",
                            ));
                        }
                    }
                }
                let kind = kind.ok_or_else(|| {
                    custom_refusal("services.job.volumes.type", "missing required mount type")
                })?;
                let source = source.ok_or_else(|| {
                    custom_refusal(
                        "services.job.volumes.source",
                        "missing required mount source",
                    )
                })?;
                let target = target.ok_or_else(|| {
                    custom_refusal(
                        "services.job.volumes.target",
                        "missing required mount target",
                    )
                })?;
                Ok(RawScratchMount {
                    kind,
                    source,
                    target,
                })
            }
        }
        deserializer.deserialize_map(MountVisitor)
    }
}
