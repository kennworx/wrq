## Decision

Publish the read snapshot after a terminal ledger change is saved, before continuing the coordinator pass. Both service modes attach their existing publisher. Do not read from a second ledger or change how admission decides.

Admission and overload freeze read sample windows indexed by job and time. Measured startup use reads only the known live containers when a quiet-ramp profile is not needed. Run-history size is read only for the configuration page, not while taking the state copy for job and replay requests. These changes leave the ledger and admission rules unchanged.

Measure age from the start of the rebuild using the coordinator's monotonic clock. The optional HTTP field and page response header describe the same snapshot as the returned rows. The CLI writes the age on stderr so the `--json` array is unchanged.
