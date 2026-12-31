use super::for_each;
use std::path::PathBuf;

// r[verify jobs.image-sources]
#[test]
fn named_image_literal_sources_follow_continuations_and_json() {
    let recipe = "\u{feff}# syntax=docker/dockerfile:1\n# escape=`\n\nFROM alpine\ncOpY --chmod=755 `\n# skipped\n  /src ./dst /opt/\nADD [\"local archive\",\"/tmp/\"]\nCOPY --from=registry/stuff /no /other\nADD https://example.invalid/file /file\n";
    let mut sources = Vec::new();
    for_each(recipe, |path| {
        sources.push(path.to_path_buf());
        Ok(())
    })
    .unwrap();
    assert_eq!(sources, ["src", "dst", "local archive"].map(PathBuf::from));
}

// r[verify jobs.image-sources]
#[test]
fn named_image_rejects_unsupported_or_malformed_sources_at_the_line() {
    for (recipe, diagnostic) in [
        ("COPY --exclude=a . /to", "unsupported COPY/ADD flag"),
        ("COPY [\"from\",]", "invalid COPY/ADD JSON"),
        ("ADD local", "needs a source and a destination"),
        ("COPY foo /dest \\", "unfinished Dockerfile instruction"),
        ("RUN <<EOF", "RUN heredocs"),
        ("ADD [\"\",\"/dest\"]", "use a literal path"),
    ] {
        let error = for_each(&format!("FROM alpine\n{recipe}"), |_| unreachable!()).unwrap_err();
        assert!(
            error.starts_with("2:") && error.contains(diagnostic),
            "{error}"
        );
    }
}
