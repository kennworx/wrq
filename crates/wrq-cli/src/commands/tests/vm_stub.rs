//! Minimal `docker --context ... exec -i <container> wrq vm <verb>` stub for `wrq-cli` unit tests.
//!
//! Provides a self-contained recording shell shim for CLI unit tests.

use std::{
    ffi::OsString,
    fs,
    os::unix::fs::PermissionsExt as _,
    path::PathBuf,
    sync::{Mutex, MutexGuard},
};

static PATH_LOCK: Mutex<()> = Mutex::new(());

pub(crate) struct VmExecStub {
    _guard: MutexGuard<'static, ()>,
    _dir: tempfile::TempDir,
    root: PathBuf,
    old_path: Option<OsString>,
}

impl VmExecStub {
    pub(crate) fn on_path() -> Self {
        let guard = PATH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = dir.path().canonicalize().unwrap();
        let bin = root.join("docker");
        let script = format!(
            "#!/bin/sh\n\
             printf '%s\\n' \"$*\" >> '{0}/calls.log'\n\
             verb=''\n\
             container=''\n\
             prev=''\n\
             for arg in \"$@\"; do\n\
               if [ \"$prev\" = '-i' ]; then container=\"$arg\"; fi\n\
               prev=\"$arg\"\n\
               verb=\"$arg\"\n\
             done\n\
             case \" $* \" in\n\
             *' exec '*)\n\
               IFS= read -r req || true\n\
               printf '%s\\n' \"$req\" >> '{0}/vm_requests.log'\n\
               reply='{0}/reply_'\"$container\"'_'\"$verb\"'.json'\n\
               if [ -f \"$reply\" ]; then\n\
                 cat \"$reply\"\n\
                 exit 0\n\
               fi\n\
               echo \"Error: No such container: $container\" >&2\n\
               exit 1;;\n\
             esac\n\
             exit 0\n",
            root.display()
        );
        fs::write(&bin, script).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap();
        let old_path = std::env::var_os("PATH");
        let mut new_path = OsString::from(root.as_os_str());
        if let Some(ref existing) = old_path {
            new_path.push(":");
            new_path.push(existing);
        }
        std::env::set_var("PATH", &new_path);
        Self {
            _guard: guard,
            _dir: dir,
            root,
            old_path,
        }
    }

    pub(crate) fn vm_response(&self, container: &str, verb: &str, reply: &str) {
        fs::write(
            self.root.join(format!("reply_{container}_{verb}.json")),
            reply,
        )
        .unwrap();
    }

    pub(crate) fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(ToOwned::to_owned)
            .collect()
    }

    pub(crate) fn vm_requests(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("vm_requests.log"))
            .unwrap_or_default()
            .lines()
            .filter(|line| !line.is_empty())
            .map(ToOwned::to_owned)
            .collect()
    }
}

impl Drop for VmExecStub {
    fn drop(&mut self) {
        match &self.old_path {
            Some(old) => std::env::set_var("PATH", old),
            None => std::env::remove_var("PATH"),
        }
    }
}
