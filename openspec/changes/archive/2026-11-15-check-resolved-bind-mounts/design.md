## Decisions

Keep the early check for literal job-tree binds. Unresolved sources do not prevent making
the override: they require the runner's later check. Compose remains the sole interpolator.

Always run `config --format json` with both Compose files and the saved attempt environment,
including jobs without persistent volumes. Inspect normalized bind mounts only in the
services the job starts; named volumes are not host paths. Require absolute resolved sources
and compare normalized path components against the whole job tree. A literal dollar sign in
a resolved path is ordinary path text. Reuse the config for persistent-volume names.

Resolution, decoding or validation failure ends the saved attempt as error before resource
creation. Keep Compose output out of diagnostics; a job-tree refusal deliberately names its
resolved source as #82 requires. No interpolation is added to wrq-core.

Verify external socket defaults, project `.env` paths, relative defaults, dependencies and
failed resolution through Runner. Check the repository's unmodified CI Compose file with
the `docker-job` service and `gate` command, without recursively running gates in the suite.
