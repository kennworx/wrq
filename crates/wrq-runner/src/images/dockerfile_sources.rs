//! Literal local inputs of a declared base image, relative to the context root.
use std::path::{Component, Path, PathBuf};

#[cfg(test)]
#[path = "tests/dockerfile_sources_tests.rs"]
mod tests;

pub(crate) fn for_each(
    recipe: &str,
    mut visit: impl FnMut(&Path) -> Result<(), String>,
) -> Result<(), String> {
    instructions(recipe, |index, instruction| {
        let error = |reason| format!("{}: {reason}", index + 1);
        let Some((mut op, mut args)) = instruction.split_once(char::is_whitespace) else {
            return Ok(());
        };
        if op.eq_ignore_ascii_case("onbuild") {
            let Some(trigger) = args.trim_start().split_once(char::is_whitespace) else {
                return Err(error("missing ONBUILD instruction".into()));
            };
            (op, args) = trigger;
        }
        let add = op.eq_ignore_ascii_case("add");
        if add || op.eq_ignore_ascii_case("copy") {
            sources(args, add, &mut visit).map_err(error)?;
        } else if op.eq_ignore_ascii_case("run")
            && args.split_whitespace().any(|word| word.starts_with("<<"))
        {
            return Err(error(
                "RUN heredocs are unsupported for declared images".into(),
            ));
        }
        Ok(())
    })
}

pub(crate) fn instructions(
    recipe: &str,
    mut visit: impl FnMut(usize, &str) -> Result<(), String>,
) -> Result<(), String> {
    let recipe = recipe.trim_start_matches('\u{feff}');
    let mut lines = recipe.lines().enumerate();
    let escape = escape_character(recipe);
    while let Some((index, line)) = lines.next() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut instruction = line.to_owned();
        while let Some(part) = instruction.trim_end().strip_suffix(escape) {
            if part.ends_with(escape) {
                break;
            }
            instruction.truncate(part.len());
            let (_, next) = lines
                .by_ref()
                .find(|(_, next)| !next.trim().is_empty() && !next.trim_start().starts_with('#'))
                .ok_or_else(|| format!("{}: unfinished Dockerfile instruction", index + 1))?;
            instruction.push_str(next.trim_end());
        }
        visit(index, &instruction)?;
    }
    Ok(())
}

fn escape_character(recipe: &str) -> char {
    for line in recipe.lines() {
        let Some((key, value)) = line
            .trim_start()
            .strip_prefix('#')
            .and_then(|line| line.split_once('='))
        else {
            break;
        };
        match key.trim().to_ascii_lowercase().as_str() {
            "escape" => return if value.trim() == "`" { '`' } else { '\\' },
            "syntax" | "check" => (),
            _ => break,
        }
    }
    '\\'
}

fn sources(
    args: &str,
    add: bool,
    visit: &mut impl FnMut(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let mut args = args.trim_start();
    let mut from = false;
    while args.starts_with("--") {
        let (flag, rest) = args.split_once(char::is_whitespace).unwrap_or((args, ""));
        match flag.split_once('=') {
            Some(("--from", value)) if !add && !value.is_empty() => from = true,
            Some(("--chown" | "--chmod", value)) if !value.is_empty() => (),
            _ => return Err(format!("unsupported COPY/ADD flag `{flag}`")),
        }
        args = rest.trim_start();
    }
    let paths = if args.starts_with('[') {
        serde_json::from_str::<Vec<String>>(args)
            .map_err(|err| format!("invalid COPY/ADD JSON: {err}"))?
    } else {
        args.split_whitespace().map(str::to_owned).collect()
    };
    let Some((_, paths)) = paths.split_last().filter(|(_, paths)| !paths.is_empty()) else {
        return Err("COPY/ADD needs a source and a destination".into());
    };
    for path in paths {
        if path.starts_with("<<") {
            return Err("COPY/ADD heredoc sources are unsupported".into());
        }
        let remote = add
            && ["http://", "https://"]
                .iter()
                .any(|prefix| path.starts_with(prefix));
        if from || remote {
            continue;
        }
        visit(&literal(path)?)?;
    }
    Ok(())
}

fn literal(source: &str) -> Result<PathBuf, String> {
    if source.is_empty() || source.contains(['$', '*', '?', '[', ']', '\\', '\0']) {
        return Err(format!(
            "unsupported local COPY/ADD source `{source}`; use a literal path"
        ));
    }
    let mut path = PathBuf::new();
    for part in Path::new(source).components() {
        match part {
            Component::RootDir | Component::CurDir => (),
            Component::Normal(name) => path.push(name),
            _ => {
                return Err(format!(
                    "local COPY/ADD source `{source}` must stay within the job tree"
                ))
            }
        }
    }
    Ok(path)
}
