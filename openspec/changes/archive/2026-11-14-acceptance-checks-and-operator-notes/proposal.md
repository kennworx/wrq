## Why

#38 carries the automated part of #33: acceptance checks 1 to 3 from #21 and
operator preparation for the job host. Existing tests cover individual ledger rules,
runner outcomes and client exit codes, but lack a named cross-job/sidecar check,
a Docker-backed queue group and cleanup assertions across the client outcomes.

## What changes

Add named local Docker acceptance groups, extend the existing outcome/interrupt
tests with per-run volumes and label-based cleanup assertions, and document
how to prepare/start the runner and interpret status. Check the job-host example
host config in the existing layout test.

## Non-goals

Deploying to the job host, acceptance check 4, implementing TLA/Quint execution, publishing
a runner image and changing production scheduling or runner behavior.
