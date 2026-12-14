//! The saved submission's selection, not the name and worktree of a later reference.
use crate::Job;
use wrq_api::types::OriginalJobSelection;
use wrq_core::{Engine, JobFile, Kind};

impl Job {
    pub(crate) fn selection_within(&self, bytes: usize) -> Option<OriginalJobSelection> {
        self.saved_selection().filter(|selection| {
            serde_json::to_vec(selection).is_ok_and(|encoded| encoded.len() <= bytes)
        })
    }

    pub(crate) fn saved_selection(&self) -> Option<OriginalJobSelection> {
        let file = JobFile::parse_saved(&self.job_file).ok()?;
        let kind = file.kind(&self.name).ok()?;
        let mut selection = OriginalJobSelection {
            worktree: self.source.worktree.clone(),
            name: self.name.clone(),
            kind: kind.as_str().into(),
            configuration: self.tla.as_ref().map(|input| input.configuration.clone()),
            size_override: self.tla.as_ref().and_then(|input| size_name(input.size)),
            args: None,
            size: None,
            engine: None,
            timeout_secs: None,
            priority: None,
            autosymmetry: None,
            tlc_opts: None,
            module: None,
            init: None,
            step: None,
            invariants: None,
            temporal: None,
            constraint: None,
            must_fail: None,
        };
        match kind {
            Kind::Tla => {
                let declaration = file.tla(&self.name).ok()??;
                let configuration = selection.configuration.as_deref()?;
                let cfg = declaration
                    .cfgs
                    .iter()
                    .find(|cfg| cfg.name() == configuration)?;
                let (size, engine, timeout, autosymmetry) = cfg.settings(declaration);
                selection.size = size_name(size);
                selection.engine = Some(engine_name(engine).into());
                selection.timeout_secs = timeout.map(|cap| cap.duration().as_secs());
                selection.priority = declaration.priority;
                selection.autosymmetry = Some(autosymmetry);
                selection.tlc_opts = Some(declaration.tlc_opts.clone());
                selection.module = Some(declaration.spec.clone());
            }
            Kind::Quint => {
                let declaration = file.quint(&self.name).ok()??;
                selection.configuration.as_ref()?;
                selection.size = size_name(declaration.size);
                selection.engine = Some(engine_name(declaration.engine).into());
                selection.timeout_secs = declaration.timeout.map(|cap| cap.duration().as_secs());
                selection.priority = declaration.priority;
                selection.tlc_opts = Some(declaration.tlc_opts.clone());
                selection.module = Some(declaration.module.clone());
                selection.init = Some(declaration.init.clone());
                selection.step = Some(declaration.step.clone());
                selection.invariants = Some(declaration.invariants.clone());
                selection.temporal.clone_from(&declaration.temporal);
                selection.constraint.clone_from(&declaration.constraint);
                selection.must_fail.clone_from(&declaration.must_fail);
            }
            Kind::Container => {
                let declaration = file.job(&self.name).ok()?;
                selection.args = Some(self.args.clone());
                selection.timeout_secs = Some(declaration.timeout.as_secs());
                selection.priority = declaration.priority;
            }
        }
        Some(selection)
    }
}

fn size_name(size: Option<wrq_core::Size>) -> Option<String> {
    size.map(|size| size.name().into())
}

fn engine_name(engine: Engine) -> &'static str {
    match engine {
        Engine::Tlx => "tlx",
        Engine::Tlc => "tlc",
    }
}
