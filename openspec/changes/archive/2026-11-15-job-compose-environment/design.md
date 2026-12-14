## Decisions

Use a string table with portable names (`[A-Za-z_][A-Za-z0-9_]*`), reserving `WRQ_` for wrq.
Reject NUL values before spawning. The sole wrq substitution is `${WRQ_JOB_ID}`; other text is
literal. Compose also receives `WRQ_JOB_ID` directly. Declared variables override the inherited
process environment and Compose's project `.env`; unrelated Docker commands inherit no job env.

Keep resolved values in the atomically saved attempt, defaulting absent fields for old attempts.
Debug formatting lists names only. Compose failures omit raw stdout/stderr, which may contain
interpolated values; they identify the action, status and environment names. Volume creation
failures likewise omit resolved names. Do not log Compose config output.

The generated override continues to enforce the admitted resources. Test parsing through
JobFile, real ruex fixture resolution through Compose, and restart/cancel through Runner.

The optional `env_file` is deferred: parsing files, path resolution, precedence and shipment
would add an additional interface beyond the required table. This change does not alter job
programs' own stdout/stderr; programs remain responsible for the text they choose to emit.
