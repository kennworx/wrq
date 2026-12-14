## Why

The client reached the runner through the Docker context named by the environment variable `WRQ_CONTEXT`, so on a machine where the variable was set in one shell and not another, or where the context `pve` pointed at another daemon, `wrq ls` failed with "No such container: wrq-runner" and nobody could tell why (#390). The owner decided the context belongs in a global config file.

## What Changes

- A client config file, `$XDG_CONFIG_HOME/wrq/config.toml` (else `~/.config/wrq/config.toml`), with `context` (default `pve`) and `runner` (default `wrq-runner`).
- Precedence: the `--context` flag, `WRQ_CONTEXT` (and `WRQ_RUNNER_CONTAINER`), the file, the default.
- `wrq config show [--json]` names each value's source; `wrq config set KEY VALUE` writes the file; `wrq config check` says whether the context's daemon has the runner.
- A missing runner container is reported with the context, its source, the daemon it points at and the fix (exit 69 as before).
- `just ci` and the scripts that reach the Docker host read the same file through `wrq config show --json`; `WRQ_CI_DOCKER_CONTEXT` stays as a deprecated alias of `WRQ_CONTEXT`.

## Capabilities

### Modified Capabilities

- `client`: The runner's Docker context and container come from a config file.

## Impact

`wrq-cli` (new `config` module, transport), `just/scripts/wrq-context.sh` and the scripts that source it, the operator documentation. No wire change. The default context without any setting changes from Docker's `default` to `pve`.
