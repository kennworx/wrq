## Decisions

- **Pure code over text.** The parser takes the file's text, the compose reader takes a function that
  reads a file, and the generator takes the CPU ids. Nothing touches the disk or Docker, so unit tests
  run on the external project's `docker.compose/ci.yml` and `db.yml` (kept as fixtures).
- **One job file shape.** `[jobs.<name>]` tables, so the file can grow other top-level tables. The job's
  `cpus` and `memory` are those of its own service; each other service it starts is a sidecar with its
  own `[jobs.<name>.sidecars.<service>]`. The job's demand on the ledger is the sum. A service the job
  starts that is not declared is an error, and so is a declared sidecar the job does not start, so the
  CPU ids divide exactly.
- **CPU ids divide, they are not shared.** The ids are sorted; the job's service takes the lowest, the
  sidecars the next ones by name. Each service gets `cpuset`, `cpus` and `mem_limit` (bytes).
- **The services limited are those started.** The job's service and what it needs, as Compose's own model
  adds it: `depends_on`, and the services named in `links`, `volumes_from` and a `service:` value of
  `network_mode`, `ipc` or `pid`. `extends` is followed within the file and into other files. The fixture's `job`
  alone is one service; `job-pg` starts `db` too, and `job-dtest` (privileged) extends `job-pg`.
- **A sidecar is never the job's own service**, refused when the file is read and again when the override is made.
- **Command.** The job's `command` has the arguments after `--` appended. Arguments with no command to
  append to are refused rather than replacing the service's own command.
- **Mounts are checked as the service ends up with them**, merged by target as Compose does, so a service
  that replaces an extended bind mount with a volume is fine. A bind source is a host path: a relative one
  is read from the directory of the file that names it, then compared with the job tree root. A source
  that holds `$` or begins with `~` cannot be told from the text (with `TREE` unset, `${TREE:-.}` is the
  compose directory), so it is refused rather than guessed; the message asks for a literal absolute path
  or a plain volume name. A variable in the name of a short-form volume is refused with it.
- **Volumes with no name are replaced.** `volumes: [/var/lib/postgresql]` makes Compose create a volume
  that nothing of wrq's labels, so the override puts a named volume `wrq-anon-<service>-<n>` (the first `n`
  the file does not already use as a volume name) at the same
  target, declared with the job's labels, and the project removes it as it removed the anonymous one. A
  volume an image declares with `VOLUME` is not in the file and is not reached.
- **Labels.** `wrq.job` and `wrq.host` on every service, each network and volume the project creates and
  the `default` network unless the file declares it (an `external` default is left alone). External
  volumes and networks exist already and are not touched.
- **Kinds.** Only `container` is read. A job of another kind is listed, so one file can hold them, and
  asking for it is an error that says so.
- **YAML.** `serde_norway`, a maintained fork of serde_yaml.

## Not here

The runner (project name, env for compose interpolation such as ci.yml's `${DEMO_CI_CPUS:?}`, creating
the declared volumes, copying outputs), the CLI wiring of `-f` and `--`, and the TLA and Quint kinds.
