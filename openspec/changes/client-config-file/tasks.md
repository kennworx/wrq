## 1. The client config

- [x] Read the config file, resolve flag over environment over file over default, and report each source.
- [x] `wrq config show`, `set` and `check`.
- [x] Explain a missing runner container with the context, its source and the daemon.

## 2. Scripts and documentation

- [x] `just/scripts/wrq-context.sh` for `just ci`, the image scripts, `docker-clean` and `runner-deploy`; `WRQ_CI_DOCKER_CONTEXT` deprecated.
- [x] Remove the `WRQ_CONTEXT=host1` prefixes from the operator guides; say to run `wrq config set context host1` once per machine.
