//! The built binary, end to end: this is what covers `main`.

use std::process::Command;

struct DockerStub {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
}

impl DockerStub {
    fn empty() -> Self {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir_in("../../tmp").unwrap();
        let root = dir.path().canonicalize().unwrap();
        let script = format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{0}/calls.log'\n\
             case \" $* \" in\n\
             *' context inspect '*) printf 'unix:///fake/docker.sock\\n'; exit 0;;\n\
             *' container inspect '*)\n\
               name=\"$(echo \"$*\" | awk '{{print $NF}}')\"\n\
               if grep -qx \"$name\" '{0}/containers.txt' 2>/dev/null; then exit 0; fi\n\
               echo \"Error: No such container: $name\" >&2; exit 1;;\n\
             *' exec '*)\n\
               echo \"Error: No such container: wrq-runner\" >&2; exit 1;;\n\
             *' ps '*)\n\
               cat '{0}/containers.txt' 2>/dev/null || true; exit 0;;\n\
             esac\n\
             exit 0\n",
            root.display()
        );
        let bin = root.join("docker");
        std::fs::write(&bin, script).unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { _dir: dir, root }
    }

    fn bin(&self) -> &std::path::Path {
        &self.root
    }

    fn path(&self) -> std::ffi::OsString {
        let existing = std::env::var_os("PATH").unwrap_or_default();
        let mut combined = std::ffi::OsString::from(self.root.as_os_str());
        if !existing.is_empty() {
            combined.push(":");
            combined.push(existing);
        }
        combined
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.root.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(ToOwned::to_owned)
            .collect()
    }

    fn add_container(&self, name: &str) {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.root.join("containers.txt"))
            .unwrap();
        writeln!(f, "{name}").unwrap();
    }

    fn clear_containers(&self) {
        let _ = std::fs::remove_file(self.root.join("containers.txt"));
    }
}

include!("cli/wait_diagnostics.rs");
include!("cli/version_transport.rs");
include!("cli/exec_deadline.rs");
include!("cli/job_controls.rs");
include!("cli/read_transport.rs");
include!("cli/list_pages.rs");
include!("cli/read_retry.rs");
include!("cli/config.rs");
include!("cli/login.rs");
