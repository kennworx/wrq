//! The version switch: a newer `wrq` placed in the state volume replaces the running one without
//! stopping the container or its jobs. The service drains as for a runner stop, then `exec`s the
//! new binary in the same process; its listening socket is handed over, so a request that arrives
//! meanwhile waits in the socket's backlog and the new version answers it.
use anyhow::Result;
use std::{
    ffi::OsString,
    fs, io,
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{fs::PermissionsExt, net::UnixListener, process::CommandExt},
    },
    path::{Path, PathBuf},
    process::Command,
};

/// The environment variable that names the inherited listening socket's descriptor.
pub(crate) const LISTEN_FD: &str = "WRQ_LISTEN_FD";
/// The environment variable that names the version a switch exec'd, as the layout names it.
const VERSION: &str = "WRQ_VERSION";
/// The environment variables that tell a switched-to version where the version before it can be
/// exec'd back, and what it was called.
pub(crate) const ROLLBACK_TO: &str = "WRQ_ROLLBACK_TO";
pub(crate) const ROLLBACK_VERSION: &str = "WRQ_ROLLBACK_VERSION";
/// The file in a version's directory that records why it was given up; a version with it is not
/// switched to again.
pub(crate) const FAILED: &str = "failed";

/// Where version `version`'s binary lives in the state directory `root`: the only place that knows
/// the layout (`versions/<version>/wrq`).
#[must_use]
pub fn binary_of(root: &Path, version: &str) -> PathBuf {
    root.join("versions").join(version).join("wrq")
}

/// The version this process runs: the one a switch exec'd, else the one built into the binary.
#[must_use]
pub fn running_version() -> String {
    std::env::var(VERSION).unwrap_or_else(|_| built_version())
}

/// The executable's own version, independent of the selected volume version.
#[must_use]
pub fn built_version() -> String {
    const SUFFIX: &str = match option_env!("WRQ_BUILD_VERSION_SUFFIX") {
        Some(suffix) => suffix,
        None => "",
    };
    format!("{}{SUFFIX}", env!("CARGO_PKG_VERSION"))
}

pub(crate) use wrq_core::version_order as order;

/// The newest version in the volume's `versions` directory that is above `running`, has an
/// executable `wrq` and was not given up. Nothing when there is none, or no directory.
pub(crate) fn newer_than(root: &Path, running: &str) -> Result<Option<String>> {
    let entries = match fs::read_dir(root.join("versions")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let floor = order(running);
    let mut best = None::<(Vec<u64>, String)>;
    for entry in entries {
        let Ok(name) = entry?.file_name().into_string() else {
            continue;
        };
        let key = order(&name);
        let runs = fs::metadata(binary_of(root, &name))
            .is_ok_and(|binary| binary.is_file() && binary.permissions().mode() & 0o111 != 0);
        let given_up = binary_of(root, &name).with_file_name(FAILED).exists()
            || crate::handover::pending(root, &name).exists();
        if runs && !given_up && key > floor && best.as_ref().is_none_or(|(top, _)| key > *top) {
            best = Some((key, name));
        }
    }
    Ok(best.map(|(_, name)| name))
}

/// Allow (or stop allowing) descriptor `fd` to survive an `exec`.
#[expect(unsafe_code, reason = "std has no call to clear close-on-exec")]
pub(crate) fn set_inherited(fd: RawFd, inherit: bool) -> io::Result<()> {
    // SAFETY: F_GETFD reads the flags of a descriptor number and touches no memory.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    let wanted = if inherit {
        flags & !libc::FD_CLOEXEC
    } else {
        flags | libc::FD_CLOEXEC
    };
    // SAFETY: F_SETFD sets the flags of a descriptor number and touches no memory.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, wanted) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Whether descriptor `fd` would survive an `exec`.
#[cfg(test)]
#[expect(unsafe_code, reason = "std has no call to read close-on-exec")]
pub(crate) fn inherited(fd: RawFd) -> bool {
    // SAFETY: F_GETFD reads the flags of a descriptor number and touches no memory.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    flags >= 0 && flags & libc::FD_CLOEXEC == 0
}

/// The listening socket the previous version handed over, named by `descriptor`, now closed on
/// `exec` again. None when there is no such variable or it names nothing open (a stale value).
#[expect(
    unsafe_code,
    reason = "a handed-over descriptor can only be taken by number"
)]
pub(crate) fn adopt(descriptor: Option<&str>) -> Option<UnixListener> {
    let fd = descriptor?.parse::<RawFd>().ok()?;
    set_inherited(fd, false).ok()?;
    // SAFETY: the previous version made this descriptor a listening socket for us and nothing else
    // in this process owns it: it was open at exec and only this call takes it.
    Some(unsafe { UnixListener::from_raw_fd(fd) })
}

/// The listening socket a switch handed over, if this process was started by one.
pub(crate) fn handed_over() -> Option<UnixListener> {
    // The variable is read and left alone: clearing it needs the environment to be touched while
    // other threads may read it. A value that names nothing open is ignored by `adopt`.
    adopt(std::env::var(LISTEN_FD).ok().as_deref())
}

/// Replace this process with `binary`, run with `args` (the first is the program name) as `version`.
/// With a `listener` descriptor the new image takes the socket over; with `previous` (its path and
/// version) it learns where to go back to. It returns only the error that kept `binary` from starting.
pub(crate) fn replace_process(
    binary: &Path,
    args: Vec<OsString>,
    version: &str,
    listener: Option<RawFd>,
    previous: Option<(&Path, &str)>,
    handover: Option<&crate::Handover>,
) -> io::Error {
    let mut args = args.into_iter();
    let mut command = Command::new(binary);
    if let Some(name) = args.next() {
        command.arg0(name);
    }
    command
        .args(args)
        .env(VERSION, version)
        .env_remove(crate::update_startup::WORKING_LEDGER);
    match listener {
        Some(fd) => {
            if let Err(error) = set_inherited(fd, true) {
                return error;
            }
            command.env(LISTEN_FD, fd.to_string());
        }
        None => {
            command.env_remove(LISTEN_FD);
        }
    }
    match previous {
        Some((path, name)) => command.env(ROLLBACK_TO, path).env(ROLLBACK_VERSION, name),
        None => command.env_remove(ROLLBACK_TO).env_remove(ROLLBACK_VERSION),
    };
    if let Some(record) = handover {
        command.env(crate::handover::ID_ENV, &record.id);
    }
    command.exec()
}

/// Only a guarded switch can have planned a target with this marker; ordinary reload and
/// startup exclude it. Keep it through the config save and handover publication.
pub(crate) fn activate_deploy(binary: &Path) -> io::Result<()> {
    let marker = binary.with_file_name(FAILED);
    match fs::read_to_string(&marker) {
        Ok(text) if text.starts_with(crate::deploy_hold::PENDING) => fs::remove_file(marker),
        Ok(_) => Err(io::Error::other("version is marked failed")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// A drained service ready to become another version: it holds the listening socket until `exec`.
pub struct Switch {
    pub(crate) root: PathBuf,
    pub(crate) version: String,
    pub(crate) binary: PathBuf,
    /// The binary this process runs now, where a failed start goes back to.
    pub(crate) previous: Option<PathBuf>,
    pub(crate) listener: UnixListener,
}

impl Switch {
    /// The switch to `version`, whose binary is where the layout puts it under `root`.
    pub(crate) fn new(root: &Path, version: String, listener: UnixListener) -> Self {
        Self {
            root: root.to_owned(),
            binary: binary_of(root, &version),
            previous: std::env::current_exe().ok(),
            version,
            listener,
        }
    }

    /// The version to switch to.
    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Become the new version in this process, with `args` (the first is the program name) and the
    /// listening socket. The new version goes back to this one if it does not become ready. It
    /// returns only the error that kept a binary from starting: when the new one does not start,
    /// that is given up (recorded) and this one is started again.
    #[must_use]
    pub fn exec(self, args: impl IntoIterator<Item = OsString>) -> anyhow::Error {
        eprintln!("wrq: switching to version {}", self.version);
        let args: Vec<OsString> = args.into_iter().collect();
        let fd = self.listener.as_raw_fd();
        let running = running_version();
        let mut handover = match crate::Handover::begin(&self.root, &running, &self.version) {
            Ok(record) => record,
            Err(error) => return error,
        };
        if let Err(error) =
            crate::update_apply::OpenApply::activate(&self.root, &running, &self.version)
        {
            return error.context("cannot activate staged runner version");
        }
        if let Err(error) = activate_deploy(&self.binary) {
            return anyhow::Error::new(error).context("cannot activate guarded deploy candidate");
        }
        if let Err(error) = crate::handover::release(&self.root, &self.version) {
            return error;
        }
        let error = replace_process(
            &self.binary,
            args.clone(),
            &self.version,
            Some(fd),
            self.previous
                .as_deref()
                .map(|path| (path, running.as_str())),
            handover.as_ref(),
        );
        let error =
            anyhow::Error::new(error).context(format!("cannot start version {}", self.version));
        let reason = format!("{error:#}");
        match crate::update_apply::settle_failed_apply(&self.root, &running, &self.version, &reason)
        {
            Ok(true) => (),
            Ok(false) => crate::switch_guard::give_up(&self.root, &self.version, &reason),
            Err(settle) => return error.context(format!("cannot settle failed apply: {settle:#}")),
        }
        if let Some(record) = &mut handover {
            record.exec_failed = Some(reason);
            // Keep the identity available even if the launcher has not yet seen the attempt.
            return match record.publish(&self.root, Some(&record.id)) {
                Ok(()) => error,
                Err(publish) => {
                    error.context(format!("cannot supersede handover.sqlite: {publish:#}"))
                }
            };
        }
        let Some(previous) = &self.previous else {
            return error;
        };
        let back = replace_process(previous, args, &running, Some(fd), None, None);
        anyhow::anyhow!("{error:#}; and cannot start version {running} again: {back}")
    }
}
