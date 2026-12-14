//! Shared entrypoint and command modules for the `wrq` client and `wrqd` server binaries.

mod commands;
mod entry;
mod launch;
mod wire;

#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::cli;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::cli_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::client;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::client_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::config;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::follow;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::history;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::history_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::hosts;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::hosts_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::install;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::lease;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::source;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::source_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::tla;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::tla_select;
#[cfg(test)]
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::tla_select_tests;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use commands::update;
pub use entry::run_main;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use launch::launcher;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use wire::http_reads;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use wire::http_transport;
#[allow(
    unused_imports,
    reason = "re-exported at crate root for sibling modules"
)]
pub(crate) use wire::transport;
