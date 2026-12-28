//! Container copy paths and archive transfer.
//! Validates archive names and streams files without allowing paths outside the destination.

use super::{fs, io, ok_empty_output, Duration, Error, Output, Path, Result};

pub(crate) fn cp_target_dir(src: &str, dest_path: &str) -> String {
    if src.ends_with("/.") || Path::new(src).is_dir() || dest_path.ends_with('/') {
        return dest_path.to_owned();
    }
    Path::new(dest_path)
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/".to_owned())
}

pub(crate) fn write_tar_for_cp_to_container<W: io::Write>(
    writer: W,
    src: &str,
    dest_path: &str,
) -> io::Result<()> {
    let mut builder = tar::Builder::new(writer);
    if let Some(dir_str) = src.strip_suffix("/.") {
        builder.append_dir_all(".", dir_str)?;
        return builder.finish();
    }
    let src_path = Path::new(src);
    if src_path.is_dir() {
        let entry_root = if dest_path.ends_with('/') {
            src_path.file_name().and_then(|n| n.to_str()).unwrap_or(".")
        } else {
            "."
        };
        builder.append_dir_all(entry_root, src_path)?;
        return builder.finish();
    }
    let file_name = if dest_path.ends_with('/') {
        src_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
    } else {
        Path::new(dest_path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("file")
    };
    builder.append_path_with_name(src_path, file_name)?;
    builder.finish()
}

#[cfg(test)]
pub(crate) fn tar_for_cp_to_container(
    src: &str,
    dst: &str,
    dest_path: &str,
) -> Result<(Vec<u8>, String)> {
    let err = |error: io::Error| Error::Docker(format!("docker cp {src} {dst}: {error}"));
    let mut buf = Vec::new();
    write_tar_for_cp_to_container(&mut buf, src, dest_path).map_err(err)?;
    Ok((buf, cp_target_dir(src, dest_path)))
}

pub(crate) fn validate_tar_rel_path(path: &Path) -> io::Result<()> {
    if path.components().any(|c| {
        matches!(
            c,
            std::path::Component::ParentDir
                | std::path::Component::RootDir
                | std::path::Component::Prefix(_)
        )
    }) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsafe tar path: {}", path.display()),
        ));
    }
    Ok(())
}

pub(super) fn cp_io_err(src: &str, dst: &str, error: io::Error) -> Error {
    if matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::FileTooLarge
    ) {
        Error::Io(error)
    } else {
        Error::Docker(format!("docker cp {src} {dst}: {error}"))
    }
}

pub(crate) fn strip_leading_normal(path: &Path) -> io::Result<&Path> {
    let mut comps = path.components();
    if !matches!(comps.next(), Some(std::path::Component::Normal(_))) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsafe tar path: {}", path.display()),
        ));
    }
    Ok(comps.as_path())
}

pub(super) fn unpack_stripped_entry<R: io::Read>(
    mut item: tar::Entry<'_, R>,
    dst_path: &Path,
    src: &str,
    dst: &str,
) -> Result<()> {
    let err = |error: io::Error| cp_io_err(src, dst, error);
    let rel = item.path().map_err(err)?.into_owned();
    let stripped = strip_leading_normal(&rel).map_err(err)?;
    if stripped.as_os_str().is_empty() {
        return Ok(());
    }
    validate_tar_rel_path(stripped).map_err(err)?;
    let link_target = item
        .link_name()
        .map_err(err)?
        .map(std::borrow::Cow::into_owned);
    if let Some(target) = &link_target {
        validate_tar_rel_path(target).map_err(err)?;
    }
    let out_file = dst_path.join(stripped);
    if let Some(parent) = out_file.parent() {
        fs::create_dir_all(parent)?;
    }
    if item.header().entry_type().is_hard_link() {
        let link = link_target.unwrap_or_default();
        let stripped_target = strip_leading_normal(&link).map_err(err)?;
        if stripped_target.as_os_str().is_empty() {
            return Err(err(io::Error::new(
                io::ErrorKind::InvalidData,
                "empty hardlink target",
            )));
        }
        validate_tar_rel_path(stripped_target).map_err(err)?;
        fs::hard_link(dst_path.join(stripped_target), &out_file).map_err(err)?;
    } else {
        item.unpack(&out_file).map_err(err)?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn unpack_dir_tar(
    tar_bytes: Vec<u8>,
    dst_path: &Path,
    src: &str,
    dst: &str,
) -> Result<()> {
    let err = |error: io::Error| cp_io_err(src, dst, error);
    fs::create_dir_all(dst_path)?;
    let mut archive = tar::Archive::new(io::Cursor::new(tar_bytes));
    for item in archive.entries().map_err(err)? {
        unpack_stripped_entry(item.map_err(err)?, dst_path, src, dst)?;
    }
    Ok(())
}

pub(super) fn engine_cp(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    src: &str,
    dst: &str,
    bound: Duration,
) -> Option<Result<Output>> {
    if let Some((container, dest_path)) = dst.split_once(':') {
        return Some(
            engine
                .copy_host_path_to_container(container, src, dest_path, bound)
                .map(|()| ok_empty_output())
                .map_err(|error| Error::Docker(format!("docker cp {src} {dst}: {error}"))),
        );
    }
    let (container, src_path) = src.split_once(':')?;
    Some(engine_cp_from_container(
        engine, container, src_path, src, dst, bound,
    ))
}

pub(super) fn engine_cp_from_container(
    engine: &dyn crate::engine::container_engine::ContainerEngine,
    container: &str,
    src_path: &str,
    src: &str,
    dst: &str,
    bound: Duration,
) -> Result<Output> {
    let err = |error: io::Error| cp_io_err(src, dst, error);
    let reader = engine
        .copy_from_container_stream(container, src_path, bound)
        .map_err(err)?;
    let dst_path = Path::new(dst);
    if dst_path.is_dir() {
        tar::Archive::new(reader).unpack(dst_path).map_err(err)?;
        return Ok(ok_empty_output());
    }
    if let Some(parent) = dst_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut archive = tar::Archive::new(reader);
    let mut entries = archive.entries().map_err(err)?;
    if let Some(entry_res) = entries.next() {
        let mut entry = entry_res.map_err(err)?;
        if entry.header().entry_type().is_dir() {
            fs::create_dir_all(dst_path)?;
            for item in entries {
                unpack_stripped_entry(item.map_err(err)?, dst_path, src, dst)?;
            }
        } else {
            let mut file = fs::File::create(dst_path)?;
            io::copy(&mut entry, &mut file)?;
        }
    }
    Ok(ok_empty_output())
}
