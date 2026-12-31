## Why

On the page of an external project's CI job (`dtest`, a compose project with Postgres and ClickHouse sidecars) the
owner asked why the tests print to stderr ([#351](https://github.com/martynovs/wrq/issues/351)). The
lines marked stderr were the sidecars' own logs (Postgres writes its normal log there), and cargo
and nextest write their progress there. The label is truthful, but the page painted every stderr
line red, so a healthy checkpoint looked like a failure, and no line said which container wrote it.

## What Changes

- The page shows a stderr line in the normal colour; a line is red only when its own text says
  error (`ERROR`, `FATAL`, a panic, a failing test), whatever the stream. The stderr filter says
  it is "what a process wrote to stderr; not necessarily an error".
- Each line of a window or tail batch names its service (`services`, parallel to `streams`; absent
  from an older coordinator) and the page shows it in a muted tag per service.
- A window or tail takes a `service` filter and carries `service_counts`; a job's detail carries
  its `service` (the one running its command) and `sidecars`. A job with sidecars opens on its main
  service, with the sidecars' hidden line counts and one click to show them.
- `wrq wait` and `wrq run` print a job with sidecars from its main service only, each line on the
  stream it came on; `--sidecars` prints the sidecars' lines too. A job without sidecars is
  unchanged.

## Capabilities

### Modified Capabilities

- `coordinator-api`: the `services` array, the `service` filter, `service_counts`, and a job's
  `service` and `sidecars`.
- `client`: `wait` and `run` replay the main service; `--sidecars`.
- `web-queue`: stderr is not an error, the service tag and the service filter.

## Impact

No stored data changes: the retained log already records each line's service. The new response
fields and query parameter are additive, so no protocol bump.
