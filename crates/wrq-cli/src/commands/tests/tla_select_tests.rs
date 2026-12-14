use crate::tla_select::{select_configurations, SelectError};
use std::path::Path;
use wrq_core::JobFile;

fn file() -> JobFile {
    JobFile::parse("[jobs.model]\nkind='tla'\nspec='Spec'\nmodel_dir='replication'\ncfgs=['A.cfg', { name='B.cfg', size='small' }]\n[jobs.other]\nkind='container'\ncpus=1\nmemory='1GiB'\ntimeout='1m'\ncompose='compose.yml'\nservice='job'\n").unwrap()
}

fn select(job: &str, requested: &[&str]) -> Result<Vec<String>, SelectError> {
    select_configurations(
        &file(),
        job,
        &requested
            .iter()
            .map(|s| (*s).to_owned())
            .collect::<Vec<_>>(),
        Path::new("/repo/tla"),
        Path::new("/repo"),
    )
    .map(|cfgs| cfgs.iter().map(|cfg| cfg.name().to_owned()).collect())
}

#[test]
fn selection_matches_names_and_normalised_paths() {
    for name in [
        "A.cfg",
        "tla/replication/A.cfg",
        "./tla/replication/A.cfg",
        "/repo/tla/replication/A.cfg",
        "tla/other/../replication/./A.cfg",
    ] {
        assert_eq!(select("model", &[name]).unwrap(), ["A.cfg"]);
    }
}

#[test]
fn selection_preserves_first_mentions_and_defaults_to_all() {
    assert_eq!(select("model", &[]).unwrap(), ["A.cfg", "B.cfg"]);
    assert_eq!(
        select("model", &["B.cfg", "A.cfg", "tla/replication/B.cfg"]).unwrap(),
        ["B.cfg", "A.cfg"]
    );
}

#[test]
fn exact_declared_name_precedes_an_earlier_path_match() {
    let file = JobFile::parse("[jobs.model]\nkind='tla'\nspec='Spec'\nmodel_dir='tla/replication'\ncfgs=[{name='A.cfg', size='small'}, {name='tla/replication/A.cfg', size='big'}]\n").unwrap();
    let selected = select_configurations(
        &file,
        "model",
        &["tla/replication/A.cfg".into(), "A.cfg".into()],
        Path::new("/repo"),
        Path::new("/repo"),
    )
    .unwrap();
    let job = file.tla("model").unwrap().unwrap();
    assert_eq!(selected, vec![job.cfgs[1].clone(), job.cfgs[0].clone()]);
}

#[test]
fn ambiguous_path_is_rejected_but_exact_names_remain_selectable() {
    let file = JobFile::parse("[jobs.model]\nkind='tla'\nspec='Spec'\nmodel_dir='tla'\ncfgs=[{name='A.cfg', size='small'}, {name='./A.cfg', size='big'}]\n").unwrap();
    let select = |name: &str| {
        select_configurations(
            &file,
            "model",
            &[name.into()],
            Path::new("/repo"),
            Path::new("/repo"),
        )
    };
    let job = file.tla("model").unwrap().unwrap();
    assert_eq!(select("A.cfg").unwrap(), vec![job.cfgs[0].clone()]);
    assert_eq!(select("./A.cfg").unwrap(), vec![job.cfgs[1].clone()]);
    let error = select("/repo/tla/A.cfg").unwrap_err();
    assert!(matches!(error, SelectError::Ambiguous { .. }));
    assert_eq!(error.to_string(), "error: job 'model' configuration path '/repo/tla/A.cfg' is ambiguous; use a declared name: A.cfg, ./A.cfg");
}

#[test]
fn selection_rejects_unknown_and_non_tla() {
    assert_eq!(
        select("model", &["missing"]).unwrap_err().to_string(),
        "error: job 'model' has no configuration 'missing'; it declares: A.cfg, B.cfg"
    );
    for path in [
        "/outside/tla/replication/A.cfg",
        "/repo/../outside/A.cfg",
        "a.cfg",
    ] {
        assert!(matches!(
            select("model", &[path]),
            Err(SelectError::Unknown { .. })
        ));
    }
    assert_eq!(
        select("other", &["A.cfg"]).unwrap_err().to_string(),
        "--config requires a TLA job"
    );
    assert!(matches!(select("absent", &[]), Err(SelectError::Job(_))));
    assert!(select("absent", &[])
        .unwrap_err()
        .to_string()
        .contains("absent"));
    assert!(matches!(
        select("model", &["/../../A.cfg"]),
        Err(SelectError::Unknown { .. })
    ));
}
