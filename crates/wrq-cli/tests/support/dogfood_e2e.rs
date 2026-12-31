//! wrq's own `clippy` job exercises passing and failing crates through the real coordinator and runner.
//! The local Docker needs `wrq-job:current` and the shared tools volume.
use super::Fixture;
use std::{fs, path::Path};

const PASSING: &str = "pub fn add(a: u32, b: u32) -> u32 {\n    a + b\n}\n";
/// `clippy::eq_op` is deny by default: a lint error without any lint configuration.
const FAILING: &str = "pub fn same(a: u32) -> bool {\n    a == a\n}\n";

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// A disposable project with wrq's real CI definition and a one-crate workspace in place of wrq's own.
struct Dogfood {
    fixture: Fixture,
}

impl Dogfood {
    fn new(lib: &str) -> Self {
        let fixture = Fixture::on_real_docker(
            "[cpus]\ntla=[]\ngeneral=[0,1]\n[memory]\ntotal='3GiB'\nreserve='1GiB'\n[disk]\nmin_free='10GiB'\nmin_free_percent=0",
        );
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let root = fixture.root();
        fs::create_dir(root.join("docker.compose")).unwrap();
        // The script uploads the whole directory as its build context, the fixture's sockets too.
        fs::write(
            root.join(".dockerignore"),
            fs::read_to_string(source.join(".dockerignore")).unwrap() + "state\nbin\n",
        )
        .unwrap();
        for file in [
            "justfile",
            "rust-toolchain.toml",
            "mise.toml",
            "mise.lock",
            "docker.compose/clippy.yml",
            "docker.compose/clippy.Dockerfile",
        ] {
            fs::copy(source.join(file), root.join(file)).unwrap();
        }
        copy_dir(&source.join("just"), &root.join("just"));
        copy_dir(
            &source.join("docker/job-image"),
            &root.join("docker/job-image"),
        );
        // Size only the demo crate's job; keep the real Compose file, tools and command.
        let mut config: toml::Value =
            toml::from_str(include_str!("../../../../.wrq.toml")).unwrap();
        let clippy = &mut config["jobs"]["clippy"];
        clippy["cpus"] = 2.into();
        clippy["memory"] = "2GiB".into();
        fs::write(root.join(".wrq.toml"), toml::to_string(&config).unwrap()).unwrap();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace]\nresolver = \"2\"\nmembers = [\"demo\"]\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("demo/src")).unwrap();
        fs::write(
            root.join("demo/Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.0.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(root.join("demo/src/lib.rs"), lib).unwrap();
        Self { fixture }
    }

    /// `wrq run clippy`'s exit code, and its output.
    fn wrq_run(&self) -> (i32, String) {
        let output = self.fixture.cmd(&["run", "clippy"]).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned()
            + &String::from_utf8_lossy(&output.stderr);
        (output.status.code().unwrap(), text)
    }
}

#[test]
pub(super) fn docker_dogfood_clippy_job_reports_the_clippy_result() {
    if !super::e2e_guard::allowed() {
        return;
    }
    for (lib, passes) in [(PASSING, true), (FAILING, false)] {
        let project = Dogfood::new(lib);
        let (job_code, job_log) = project.wrq_run();
        assert_eq!(job_code == 0, passes, "job:\n{job_log}");
        // The step markers the filtered report reads survive the job's log.
        assert!(job_log.contains("[step 1 clippy: started]"), "{job_log}");
        let result = if passes { "passed" } else { "failed" };
        assert!(
            job_log.contains(&format!("[step 1 clippy: {result}")),
            "{job_log}"
        );
    }
}
