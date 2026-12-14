use crate::store_tests::{level, run};
use crate::{Coordinator, Request, RunEntry, RunKey, RunList, RunQuery, SqliteStore, Store};
use wrq_core::HostConfig;
use wrq_runner::Outcome;

pub(crate) fn open(root: &std::path::Path) -> Coordinator<SqliteStore> {
    let config = HostConfig::parse("[cpus]\ntla=[0,1,2,3]\ngeneral=[]\n[memory]\ntotal='64GiB'\nreserve='1GiB'\n[tla]\ntlx_rev='abc'").unwrap();
    Coordinator::open(
        SqliteStore::open(&root.join("state.sqlite")).unwrap(),
        root.into(),
        config,
        1000,
    )
    .unwrap()
}

pub(crate) fn query() -> RunQuery {
    RunQuery {
        key: run("a", "Spec.cfg", 100).key,
        outcome: None,
        complete: None,
        engine: None,
        spec_hash: None,
        config_hash: None,
        comparable: None,
    }
}

/// A run of `Spec.cfg` with its engine, spec and configuration hash.
pub(crate) fn hashed(name: &str, ended: u64, engine: &str, spec: &str, config: &str) -> RunEntry {
    let mut entry = run(name, "Spec.cfg", ended);
    entry.engine = engine.into();
    entry.spec_hash = Some(spec.into());
    entry.config_hash = Some(config.into());
    entry
}

/// The runs `query` lists, each with `!` after the name when it is not comparable.
fn listed(coordinator: &mut Coordinator<SqliteStore>, query: &RunQuery) -> Vec<String> {
    let mut request = Request::new("runs");
    request.runs = Some(query.clone());
    let list = coordinator.handle(&request, 1).unwrap().runs.unwrap();
    list.runs
        .iter()
        .map(|view| {
            format!(
                "{}{}",
                view.entry.run,
                if view.comparable { "" } else { "!" }
            )
        })
        .collect()
}

/// Five runs of one key and one of another: `d` is the newest and has an edited spec, `e` ran
/// with another configuration, `c` is a partial tlc run, `b` ended unexpectedly.
fn filled(root: &std::path::Path) -> Coordinator<SqliteStore> {
    let mut coordinator = open(root);
    let mut b = hashed("b", 200, "tlx", "spec", "c1");
    b.outcome = Outcome::Unexpected;
    let mut c = hashed("c", 300, "tlc", "spec", "c1");
    (c.outcome, c.complete) = (Outcome::Timeout, false);
    for entry in [
        hashed("a", 100, "tlx", "spec", "c1"),
        b,
        c,
        hashed("d", 400, "tlx", "edited", "c1"),
        hashed("e", 150, "tlx", "spec", "c2"),
        run("other", "Other.cfg", 500),
    ] {
        coordinator.store.record_run(&entry, &[level(1)]).unwrap();
    }
    coordinator
}

#[test]
fn client_runs_contract_matches_exec_response() {
    assert!(wrq_api::api::wrq::document()["paths"]["/api/v1/client/runs"]["get"].is_object());
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = filled(root.path());
    let mut request = Request::new("runs");
    request.runs = Some(query());
    let json = serde_json::to_value(coordinator.handle(&request, 1).unwrap()).unwrap();
    let generated: wrq_api::types::ClientRuns = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(generated).unwrap(), json);
}

#[test]
fn the_list_filters_by_outcome_complete_engine_and_comparability() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = filled(root.path());
    let mut ask = |change: &dyn Fn(&mut RunQuery)| {
        let mut asked = query();
        change(&mut asked);
        listed(&mut coordinator, &asked)
    };
    // Newest first, the key's runs only; the newest run is the reference without a given one.
    assert_eq!(ask(&|_| {}), ["d", "c!", "b!", "e!", "a!"]);
    assert_eq!(
        ask(&|q| q.outcome = Some("passed".into())),
        ["d", "e!", "a!"]
    );
    assert_eq!(ask(&|q| q.outcome = Some("timeout".into())), ["c!"]);
    assert_eq!(ask(&|q| q.outcome = Some("unexpected".into())), ["b!"]);
    assert_eq!(ask(&|q| q.complete = Some(false)), ["c!"]);
    assert_eq!(ask(&|q| q.complete = Some(true)), ["d", "b!", "e!", "a!"]);
    assert_eq!(ask(&|q| q.engine = Some("tlc".into())), ["c!"]);
    assert_eq!(
        ask(&|q| q.engine = Some("tlx".into())),
        ["d", "b!", "e!", "a!"]
    );
    // A given spec hash is the reference: only the edited run differs from it.
    let spec = |q: &mut RunQuery| q.spec_hash = Some("spec".into());
    assert_eq!(ask(&spec), ["d!", "c", "b", "e", "a"]);
    assert_eq!(
        ask(&|q| {
            spec(q);
            q.comparable = Some(true);
        }),
        ["c", "b", "e", "a"]
    );
    assert_eq!(
        ask(&|q| {
            spec(q);
            q.comparable = Some(false);
        }),
        ["d!"]
    );
    // A given configuration hash is compared too, and one hash alone leaves the other open.
    assert_eq!(
        ask(&|q| {
            spec(q);
            q.config_hash = Some("c1".into());
            q.comparable = Some(true);
        }),
        ["c", "b", "a"]
    );
    assert_eq!(
        ask(&|q| q.config_hash = Some("c2".into())),
        ["d!", "c!", "b!", "e", "a!"]
    );
    // Filters combine.
    assert_eq!(
        ask(&|q| {
            spec(q);
            q.engine = Some("tlx".into());
            q.complete = Some(true);
            q.comparable = Some(true);
            q.outcome = Some("passed".into());
        }),
        ["e", "a"]
    );
}

#[test]
fn a_run_without_hashes_is_not_comparable_with_a_given_reference() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(root.path());
    let mut legacy = hashed("old", 100, "tlx", "spec", "c1");
    (legacy.spec_hash, legacy.config_hash) = (None, None);
    coordinator.store.record_run(&legacy, &[]).unwrap();
    coordinator
        .store
        .record_run(&hashed("new", 200, "tlx", "spec", "c1"), &[])
        .unwrap();
    assert_eq!(listed(&mut coordinator, &query()), ["new", "old!"]);
    let mut given = query();
    given.spec_hash = Some("spec".into());
    assert_eq!(listed(&mut coordinator, &given), ["new", "old!"]);
}

#[test]
fn client_series_contract_matches_exec_response() {
    assert!(wrq_api::api::wrq::document()["paths"]["/api/v1/client/series"]["get"].is_object());
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = filled(root.path());
    let mut request = Request::new("series");
    request.id = Some("b".into());
    let json = serde_json::to_value(coordinator.handle(&request, 1).unwrap()).unwrap();
    let generated: wrq_api::types::ClientSeries = serde_json::from_value(json.clone()).unwrap();
    assert_eq!(serde_json::to_value(generated).unwrap(), json);
}

#[test]
fn a_series_is_fetched_on_demand_and_an_unknown_run_is_refused() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = filled(root.path());
    let mut request = Request::new("series");
    request.id = Some("b".into());
    let series = coordinator.handle(&request, 1).unwrap().series.unwrap();
    assert_eq!((series.run.as_str(), series.series), ("b", vec![level(1)]));
    request.id = Some("nobody".into());
    let refused = coordinator.handle(&request, 1).unwrap_err();
    assert!(refused.is::<crate::history_query::NoSuchRun>(), "{refused}");
    request.id = None;
    coordinator.handle(&request, 1).unwrap_err();
    coordinator.handle(&Request::new("runs"), 1).unwrap_err();
}

#[test]
fn the_list_names_its_key_and_the_reference_it_compared_with() {
    let root = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = filled(root.path());
    let mut request = Request::new("runs");
    request.runs = Some(query());
    let list: RunList = coordinator.handle(&request, 1).unwrap().runs.unwrap();
    let key = RunKey {
        project: "p".into(),
        job: "model".into(),
        configuration: "Spec.cfg".into(),
    };
    assert_eq!(list.key, key);
    assert_eq!(list.reference.spec_hash.as_deref(), Some("edited"));
    assert_eq!(list.reference.config_hash.as_deref(), Some("c1"));
    // The entry's own fields sit beside the flag, as the page reads them.
    let json = serde_json::to_value(&list.runs[0]).unwrap();
    assert_eq!(json["run"], "d");
    assert_eq!(json["comparable"], true);
    assert_eq!(json["outcome"], "Passed");
}

#[test]
fn the_outcome_filter_tells_a_pause_from_a_stop_at_the_cap() {
    use wrq_runner::{Pause, PauseKind};
    let dir = tempfile::tempdir_in("../../tmp").unwrap();
    let mut coordinator = open(dir.path());
    let paused = |name: &str, ended, kind| {
        let mut entry = hashed(name, ended, "tlx", "spec", "c1");
        entry.outcome = Outcome::Paused(Pause::new(kind, "t"));
        entry.complete = false;
        entry
    };
    for entry in [
        paused("asked", 100, PauseKind::Requested),
        paused("capped", 200, PauseKind::Cap),
        paused("cut", 300, PauseKind::Interrupted),
    ] {
        coordinator.store.record_run(&entry, &[level(1)]).unwrap();
    }
    let mut ask = |name: &str| {
        let mut query = query();
        query.outcome = Some(name.into());
        listed(&mut coordinator, &query)
    };
    assert_eq!(ask("at_cap"), ["capped"]);
    assert_eq!(ask("paused"), ["cut", "asked"]);
}
