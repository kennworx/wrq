## Why

Issue #72: projects such as ruex interpolate variables in Compose, but a job cannot declare
them. Setting them on the runner ties it to one project and image tag.

## What Changes

- Add a per-container-job string `env` table, with validated names and no `WRQ_` declarations.
- Supply `WRQ_JOB_ID` to Compose and expand `${WRQ_JOB_ID}` in declared values.
- Save the resolved environment in the attempt and use it for every Compose invocation only.
- Report environment names, never values, in diagnostics and debug output.

## Impact

Job-file parsing, runner Compose commands and attempt persistence; DESIGN section 3 and the
job-file/container-runner specifications. Existing declarations default to an empty table.
