//! Standalone local fixture HTTP service for development.
use std::{
    path::PathBuf,
    sync::{atomic::AtomicBool, Arc},
};

fn parse_args() -> anyhow::Result<(PathBuf, String)> {
    let mut args = std::env::args_os().skip(1);
    let root = PathBuf::from(
        args.next()
            .ok_or_else(|| anyhow::anyhow!("usage: wrq-fixture-server ROOT ADDRESS"))?,
    );
    let address = args
        .next()
        .ok_or_else(|| anyhow::anyhow!("usage: wrq-fixture-server ROOT ADDRESS"))?
        .into_string()
        .map_err(|_| anyhow::anyhow!("address is not UTF-8"))?;
    Ok((root, address))
}

fn install_stop_signals() -> anyhow::Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGINT, Arc::clone(&stop))?;
    signal_hook::flag::register(signal_hook::consts::SIGTERM, Arc::clone(&stop))?;
    Ok(stop)
}

fn main() -> anyhow::Result<()> {
    let (root, address) = parse_args()?;
    let stop = install_stop_signals()?;
    let coordinator = wrq_coordinator::fixtures::preview(&root)?;
    wrq_coordinator::fixture_server::serve(coordinator, &root, &address, &stop, |address| {
        println!("{address}");
    })
}
