//! `wrq tla runs` and `wrq tla series`: the run history of a job's configuration, read from the
//! coordinator.
use crate::{cli::RunsArgs, source, transport};
use anyhow::{Context, Result};
use std::io::Write;
use wrq_coordinator::{Request, RunKey, RunList, RunQuery};

/// The query `args` ask for, in the project the current directory belongs to unless named.
fn query(args: &RunsArgs, project: String) -> RunQuery {
    RunQuery {
        key: RunKey {
            project,
            job: args.name.clone(),
            configuration: args.configuration.clone(),
        },
        outcome: args.outcome.clone(),
        complete: args.complete,
        engine: args.engine.clone(),
        spec_hash: args.spec.clone(),
        config_hash: args.config.clone(),
        comparable: args.comparable,
    }
}

pub(crate) fn runs(args: &RunsArgs, out: &mut impl Write) -> Result<u8> {
    let project = match &args.project {
        Some(project) => project.clone(),
        None => source::identify(&std::env::current_dir()?)?.1.project,
    };
    let mut request = Request::new("runs");
    request.runs = Some(query(args, project));
    let list = transport::call(&request)?
        .runs
        .context("coordinator sent no runs; update the coordinator")?;
    write_runs(&list, args.json, out)?;
    Ok(0)
}

pub(crate) fn series(run: &str, out: &mut impl Write) -> Result<u8> {
    let mut request = Request::new("series");
    request.id = Some(run.into());
    let series = transport::call(&request)?
        .series
        .context("coordinator sent no series; update the coordinator")?;
    serde_json::to_writer(&mut *out, &series)?;
    writeln!(out)?;
    Ok(0)
}

/// One line per run: id, outcome, complete or partial, engine, comparable or not, running time.
pub(crate) fn write_runs(list: &RunList, json: bool, out: &mut impl Write) -> Result<()> {
    if json {
        serde_json::to_writer(&mut *out, list)?;
        writeln!(out)?;
        return Ok(());
    }
    for view in &list.runs {
        let entry = &view.entry;
        writeln!(
            out,
            "{} {} {} {} {} {}ms",
            entry.run,
            wrq_coordinator::outcome_name(&entry.outcome),
            if entry.complete {
                "complete"
            } else {
                "partial"
            },
            entry.engine,
            if view.comparable {
                "comparable"
            } else {
                "not-comparable"
            },
            entry.running_ms
        )?;
    }
    Ok(())
}
