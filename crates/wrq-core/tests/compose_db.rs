//! The runnable database example exercises the same Compose features as the CI fixtures.
use std::{collections::BTreeSet, fs, path::Path};
use wrq_core::{compose_override, Compose, JobFile, OverrideRequest};

#[test]
fn compose_db_example_parses_and_overrides_both_jobs() {
    let tree = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/compose-db");
    let file = JobFile::parse(&fs::read_to_string(tree.join(".wrq.toml")).unwrap()).unwrap();
    for (name, service, privileged) in [("gate", "job-pg", false), ("dtest", "job-dtest", true)] {
        let job = file.job(name).unwrap();
        let compose = Compose::load(&tree, &job.compose, &|path| fs::read_to_string(path)).unwrap();
        assert_eq!(job.service, service);
        assert_eq!(job.resources.cpus, 2);
        assert_eq!(job.resources.memory.bytes(), 384 * 1024 * 1024);
        assert_eq!(job.volumes, ["registry", "target"]);
        assert_eq!(job.outputs, [Path::new("result.txt")]);
        assert_eq!(
            compose.started_by(service).unwrap(),
            BTreeSet::from([service.into(), "db".into()])
        );
        assert_eq!(
            compose.privileged_services(service).unwrap(),
            if privileged {
                BTreeSet::from([service.into()])
            } else {
                BTreeSet::new()
            }
        );
        assert_eq!(job.privileged_services.contains(service), privileged);
        let yaml = compose_override(&OverrideRequest {
            job,
            compose: &compose,
            job_id: "example",
            project_name: "wrq-example",
            host: "test",
            cpu_ids: &[0, 1],
            args: &["hold".into()],
            tests_pool: None,
        })
        .unwrap()
        .to_yaml()
        .unwrap();
        let doc: serde_norway::Value = serde_norway::from_str(&yaml).unwrap();
        let services = doc.get("services").unwrap();
        let main = services.get(service).unwrap();
        assert_eq!(main.get("cpuset").unwrap().as_str(), Some("0-1"));
        assert_eq!(main.get("cpus").unwrap().as_u64(), Some(2));
        assert_eq!(
            main.get("mem_limit").unwrap().as_u64(),
            Some(384 * 1024 * 1024)
        );
        assert_eq!(
            main.get("command").unwrap(),
            &serde_norway::from_str::<serde_norway::Value>("[gate, hold]").unwrap()
        );
        let db = services.get("db").unwrap();
        assert_eq!(db.get("cpuset").unwrap().as_str(), Some("0-1"));
        assert_eq!(db.get("cpus").unwrap().as_u64(), Some(2));
        assert_eq!(
            db.get("mem_limit").unwrap().as_u64(),
            Some(384 * 1024 * 1024)
        );
        assert_eq!(
            job.env
                .for_job("example")
                .values()
                .get("SHAPED_RUN")
                .unwrap(),
            "example"
        );
    }
}
