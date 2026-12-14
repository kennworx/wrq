## Why

Review of #72 found that public coordinator records still exposed the original env table,
and job variables could redirect Compose to a daemon different from observation and cleanup.

## What Changes

- Remove raw declarations from public job records and from Submission/Job debug output.
- Keep full declarations in durable coordinator state for execution and recovery.
- Reject Docker client control variables at parsing and before every Compose call, including
  when recovering attempts saved before this validation existed.

## Impact

Coordinator response/debug records, job environment validation, runner Compose calls and their
tests. The wire field remains a string, empty in public records. Persistence keeps its format.
