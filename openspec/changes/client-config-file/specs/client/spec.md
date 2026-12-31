## ADDED Requirements
### Requirement: Client config file
The client SHALL take the Docker context that reaches the runner and the runner's container name from
the first of: the --context flag, the environment (WRQ_CONTEXT, WRQ_RUNNER_CONTAINER), the keys
context and runner of the file $XDG_CONFIG_HOME/wrq/config.toml (else ~/.config/wrq/config.toml),
then the defaults `default` and `wrq-runner`. A missing file SHALL be accepted; an unreadable or malformed
file, an unknown key or a key that is not a name SHALL be refused with the file's path and, for a
syntax fault, its line. wrq config show SHALL print each effective value with its source (flag, env,
file PATH or default), wrq config set KEY VALUE SHALL write the file, and wrq config check SHALL
say whether the context's daemon has the runner container and, if not, which containers it does see.

#### Scenario: Precedence
- **WHEN** the flag, WRQ_CONTEXT and the file each name a context
- **THEN** the flag's is used, then WRQ_CONTEXT's, then the file's, and show names the source

#### Scenario: Set and show
- **WHEN** wrq config set context far is run and then wrq config show
- **THEN** show prints far with the source file PATH

#### Scenario: Malformed file
- **WHEN** the file has a syntax fault on line 2
- **THEN** any command is refused with a message naming the path and line 2

### Requirement: Missing runner explained
When the runner container is not found on the context's daemon, the client SHALL print the context,
where it came from, the daemon the context points at and the command that sets another context,
and exit 69.

#### Scenario: No such container
- **WHEN** the daemon answers "No such container" for the runner
- **THEN** the message reads context `default` (from default) points at HOST and has no container wrq-runner, with the fix
