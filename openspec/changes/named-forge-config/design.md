## Decisions

Parse each table by `kind`, using the Forgejo decoder only for `forgejo`. Keep the old single-forge
ledger snapshot readable under the name `forgejo`; snapshot compatibility does not admit old host TOML.
The operator guide records the coordinated file and build switch.

Each name owns its poll and metadata state. The queue and admission remain host-wide. Retain the
job's origin so outcome lookup cannot fall back to another forge. Keep the original single forge's
unqualified handle, job ID and admission history namespace bound to its name across config changes
and restarts; other forges qualify those keys by name.
