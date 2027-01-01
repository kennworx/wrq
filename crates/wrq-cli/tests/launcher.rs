//! The image's startup launcher, against a disposable state volume.
#![expect(
    clippy::unwrap_used,
    reason = "fixture failures retain their call site"
)]
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::PermissionsExt,
    process::{Command, Stdio},
};

include!("launcher/intent.rs");
include!("launcher/history.rs");

fn version(root: &std::path::Path, name: &str, protocol: u32, script: &str) {
    let path = root.join("versions").join(name);
    fs::create_dir_all(&path).unwrap();
    fs::write(
        path.join("manifest.toml"),
        format!("version = '{name}'\nprotocol = {protocol}\nledger_schema = 1\n"),
    )
    .unwrap();
    fs::write(
        path.join("wrq"),
        format!(
            "#!/bin/sh\n{}\n{script}\n",
            include_str!("launcher/reports.sh")
        ),
    )
    .unwrap();
    fs::set_permissions(path.join("wrq"), fs::Permissions::from_mode(0o755)).unwrap();
}

fn pin_aware_version(root: &std::path::Path, name: &str, protocol: u32, script: &str) {
    version(
        root,
        name,
        protocol,
        &format!(
            r#"if [ "$1" = version ]; then
    printf '%s\n' '{{"protocol":{protocol},"ledger_schema":1,"retention_pins":true}}'
    exit 0
fi
{script}"#
        ),
    );
}

fn cooperative(schema: u32, script: &str) -> String {
    format!(
        r#"if [ "$1" = version ]; then
    printf '%s\n' '{{"protocol":{},"ledger_schema":{schema},"handover":true,"working_ledger":true}}'
    exit 0
fi
{script}"#,
        wrq_core::PROTOCOL_VERSION
    )
}

include!("launcher/startup_protocol.rs");
#[path = "launcher/mod.rs"]
mod launcher;
include!("launcher/fallback.rs");
include!("launcher/fallback_order.rs");
include!("launcher/retention_pins.rs");
