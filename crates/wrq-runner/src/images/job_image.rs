//! Local generic job image checks on the same engine that will build the image.
use std::{collections::BTreeMap, path::PathBuf};

use crate::{
    docker::{inspect_images, local_image_name, text, words, ImageInfo},
    runner::{Error, Result},
};

#[cfg(test)]
#[path = "tests/job_image_tests.rs"]
mod tests;

const CURRENT: &str = "wrq-job:current";
const PIN: &str = include_str!("../../../../just/deps/job-image");
const SELECTED: &str = "localhost/wrq-job:selected";

pub(crate) struct JobImage {
    pub dockerfile: PathBuf,
    pub configured: Option<String>,
    pub lock_path: PathBuf,
    pub claims: crate::Claims,
    pub options: Vec<String>,
}

impl JobImage {
    pub fn check(&self, mut log: impl FnMut(&str) -> Result<()>) -> Result<()> {
        let recipe = std::fs::read_to_string(&self.dockerfile)?;
        let pin = PIN
            .lines()
            .find_map(|line| line.strip_prefix("tag="))
            .unwrap_or_default();
        let content = format!("wrq-job:{pin}");
        let references = bases(&recipe, &self.options);
        let mut references = references
            .iter()
            .filter(|(_, reference)| {
                let name = local_image_name(reference);
                self.configured
                    .as_deref()
                    .and_then(|image| image.strip_prefix("localhost/"))
                    == Some(name)
                    || name == CURRENT
                    || name == content
            })
            .peekable();
        if references.peek().is_none() {
            return Ok(());
        }
        let engine = text(&words(&["info", "--format", "{{.DockerRootDir}}"]));
        let store = engine.as_deref().map_or("unknown", str::trim);
        let mut lookups = Vec::new();
        let mut repairs = Vec::new();
        let result = (|| {
            let lock = crate::image_build::alias_lock(&self.lock_path)?;
            lock.lock()?;
            for (written, reference) in references {
                let mut found = "unknown";
                let mut resolved = reference.clone();
                let result = self.lookup(reference, &mut found, &mut resolved, &mut repairs);
                lookups.push(format!(
                    "ref={written} resolved={resolved} found={found} error={}",
                    result.is_err()
                ));
                result?;
            }
            Ok(())
        })();
        log(&format!(
            "wrq: image store lookup engine={store} {}",
            lookups.join("; ")
        ))?;
        for line in repairs {
            eprintln!("{line}");
            log(&line)?;
        }
        result
    }

    fn lookup(
        &self,
        reference: &str,
        found: &mut &str,
        resolved: &mut String,
        repairs: &mut Vec<String>,
    ) -> Result<()> {
        let name = local_image_name(reference);
        let mut image = inspect(reference)?;
        *found = if image.is_some() { "true" } else { "false" };
        if image.is_none() && name == CURRENT {
            if let Some(selected) = inspect(SELECTED)? {
                self.claims.ensure_not_sweep_reserved(&selected.id)?;
                text(&words(&["tag", &selected.id, reference]))?;
                repairs.push(format!(
                    "wrq: re-tagged {reference} from {SELECTED} ({})",
                    selected.id
                ));
                image = inspect(reference)?;
            }
        }
        let Some(image) = image else {
            return Err(Error::Invalid(format!(
                "base image {reference} is not in the image store"
            )));
        };
        self.claims.ensure_not_sweep_reserved(&image.id)?;
        *found = "true";
        if let Some(tag) = image.repo_tags.iter().find(|tag| {
            local_image_name(tag) == name || tag.strip_prefix("docker.io/library/") == Some(name)
        }) {
            resolved.clone_from(tag);
        }
        Ok(())
    }
}

fn inspect(reference: &str) -> Result<Option<ImageInfo>> {
    Ok(inspect_images(&[reference.into()])?.pop())
}

pub(crate) fn bases(recipe: &str, options: &[String]) -> BTreeMap<String, String> {
    resolve_bases(recipe, options).0
}

pub(crate) fn resolve_bases(recipe: &str, options: &[String]) -> (BTreeMap<String, String>, bool) {
    let overrides: BTreeMap<_, _> = options
        .iter()
        .filter_map(|option| option.strip_prefix("--build-arg=")?.split_once('='))
        .collect();
    let mut args = BTreeMap::new();
    let mut bases = BTreeMap::new();
    let mut stages = std::collections::BTreeSet::new();
    let mut in_stage = false;
    let mut complete = true;
    let parsed = crate::dockerfile_sources::instructions(recipe, |_, line| {
        let mut words = line.split_whitespace();
        let Some(op) = words.next() else {
            return Ok(());
        };
        if op.eq_ignore_ascii_case("arg") && !in_stage {
            if let Some(arg) = words.next() {
                let (name, default) = arg
                    .split_once('=')
                    .map_or((arg, None), |(name, default)| (name, Some(default)));
                if let Some(value) = overrides.get(name) {
                    args.insert(name.to_owned(), (*value).to_owned());
                } else if let Some(default) = default {
                    if let Some(value) = expand_reference(default.trim_matches(['\'', '"']), &args)
                    {
                        args.insert(name.to_owned(), value);
                    } else {
                        args.remove(name);
                    }
                }
            }
        } else if op.eq_ignore_ascii_case("from") {
            in_stage = true;
            if let Some(written) = words.find(|word| !word.starts_with("--")) {
                if let Some(reference) = expand_reference(written, &args) {
                    if !reference.eq_ignore_ascii_case("scratch")
                        && !stages.contains(&reference.to_ascii_lowercase())
                    {
                        bases.insert(written.to_owned(), reference);
                    }
                } else {
                    complete = false;
                }
                if let (Some(op), Some(name)) = (words.next(), words.next()) {
                    if op.eq_ignore_ascii_case("as") {
                        stages.insert(name.to_ascii_lowercase());
                    }
                }
            } else {
                complete = false;
            }
        }
        Ok(())
    });
    (bases, complete && in_stage && parsed.is_ok())
}

fn variable_end(text: &str) -> usize {
    text.bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
        .count()
}

// Recognize Dockerfile ARG substitutions anywhere in a FROM operand. Do not guess a
// reference if its expansion depends on an unknown argument or unhandled syntax.
fn expand_reference(mut word: &str, args: &BTreeMap<String, String>) -> Option<String> {
    let mut expanded = String::new();
    while let Some((prefix, tail)) = word.split_once('$') {
        expanded.push_str(prefix);
        let (value, rest) = if let Some(braced) = tail.strip_prefix('{') {
            let (param, rest) = braced.split_once('}')?;
            let (name, modifier) = param.split_at(variable_end(param));
            let value = args.get(name).map(String::as_str);
            let value = if modifier.is_empty() {
                value?
            } else {
                let (value, modifier) =
                    modifier.strip_prefix(':').map_or((value, modifier), |op| {
                        (value.filter(|value| !value.is_empty()), op)
                    });
                let mut chars = modifier.chars();
                match chars.next()? {
                    '-' => value.unwrap_or(chars.as_str()),
                    '+' => value.map_or("", |_| chars.as_str()),
                    _ => return None,
                }
            };
            (value, rest)
        } else {
            let (name, rest) = tail.split_at(variable_end(tail));
            (args.get(name)?.as_str(), rest)
        };
        if value.contains('$') {
            return None;
        }
        expanded.push_str(value);
        word = rest;
    }
    expanded.push_str(word);
    Some(expanded)
}
