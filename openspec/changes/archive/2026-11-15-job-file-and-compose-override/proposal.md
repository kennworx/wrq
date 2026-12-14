## Why

A container job is named in a project's `.wrq.toml` and runs as a compose project that wrq limits and
pins. Before the runner (task 31) or the client (task 32) can start anything, wrq must turn a job's name
into everything it needs: the job's declared resources, timeout and files, and the compose override that
pins and limits each service. Both are data, so they can be built and checked with no Docker.
Issue 30; decided in issues 15 and 18.

## What Changes

- A job file parser for `.wrq.toml`: named container jobs with CPUs, memory, a required timeout, an
  optional priority, a compose file and service, a command, sidecars, volumes and outputs; a job missing
  CPUs, memory or a timeout is rejected with the field named; a host cap clamps the timeout.
- The search for the default job file from the working directory up to the git root.
- A compose file reader: the services a job starts (its service and what that depends on, `extends`
  followed) and their bind mounts.
- A compose override generator: from a parsed job and the CPU ids the ledger assigned, each service's
  `cpuset`, `cpus` and `mem_limit`, and the job id and host labelled on everything; bind mounts of the job
  tree rejected.

## Capabilities

### New Capabilities

- `job-file`: the job file, its jobs and their declared resources.
- `compose-override`: the override that pins, limits and labels a job's compose project.

### Modified Capabilities

None.

## Impact

`wrq-core` gains `units`, `job_file`, `compose` and `compose_override` modules and the dependencies
`serde`, `toml`, `serde_norway` and `thiserror`. Nothing is wired into the CLI yet: `-f`, `--` and the
commands arrive with the client task.
