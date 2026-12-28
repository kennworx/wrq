//! Job cancellation, priority and Manager credentials.
//! Scopes mutations to the submitting worktree unless authorized otherwise.

use super::{source, transport, Request, Result, Write};

pub(super) fn set_priority(id: &str, priority: i32, out: &mut impl Write) -> Result<u8> {
    let mut request = Request::new("priority");
    request.id = Some(id.into());
    request.worktree = Some(source::identify(&std::env::current_dir()?)?.1.worktree);
    request.priority = Some(priority);
    transport::call(&request)?;
    writeln!(out, "{id} priority {priority}")?;
    Ok(0)
}

pub(super) fn manager_credential(
    args: &crate::cli::ManagerArgs,
) -> Option<wrq_manager::ManagerCredential> {
    args.manager_credential
        .clone()
        .or_else(|| std::env::var_os("WRQ_MANAGER_CREDENTIAL_FILE").map(Into::into))
        .as_deref()
        .and_then(wrq_manager::ManagerCredential::read)
}

pub(super) fn cancel(
    id: Option<&str>,
    all: bool,
    project: Option<&str>,
    manager: &crate::cli::ManagerArgs,
    out: &mut impl Write,
) -> Result<u8> {
    let mut request = Request::new(if all { "cancel-all" } else { "cancel" });
    request.manager_credential = manager_credential(manager);
    anyhow::ensure!(
        !all || request.manager_credential.is_some(),
        "cancel --all requires a Manager credential\nManager credential absent or invalid"
    );
    request.id = id.map(str::to_owned);
    if let Some(project) = project {
        request.cancel_project = Some(project.to_owned());
    } else {
        request.worktree = Some(source::identify(&std::env::current_dir()?)?.1.worktree);
    }
    for job in transport::call(&request)?.jobs {
        writeln!(out, "{} {:?}", job.id, job.phase)?;
    }
    Ok(0)
}
