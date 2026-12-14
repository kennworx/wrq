## Decisions

- Compare the candidate's manifest schema with SQLite's committed `user_version` before spawning the candidate. An absent ledger needs no snapshot.
- Use SQLite `VACUUM INTO` so one read snapshot includes committed WAL contents, regardless of checkpoint state. Sync the standalone database and publish its directory before starting migration. Rotate only after publication.
- Describe the actual disposition on give-up. A candidate using the shared ledger does not prove who wrote it, so a snapshot is not applied automatically to that ledger.
