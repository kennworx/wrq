## ADDED Requirements

### Requirement: One shared tools volume per Docker host

wrq SHALL define the tools volume once: its name `wrq-tools`, its path `/opt/wrq/tools` in a job container, its labels and its size cap. The Docker host SHALL hold one such volume, created by wrq with `wrq.managed=true`, `wrq.component=tools`, `wrq.persistent=true` and `wrq.created`, before the first job that mounts it, and never relabelled. Nothing wrq runs SHALL remove it: neither the runner's sweep, a job's cleanup, the Forgejo task cleanup nor `just docker-clean`.

#### Scenario: The first job on an empty host

- **WHEN** a job that mounts the volume starts and no volume `wrq-tools` exists
- **THEN** wrq creates it with the labels above, and the job mounts it read-write at `/opt/wrq/tools`

#### Scenario: Cleanup meets the volume

- **WHEN** the sweep runs, a job ends, or `just docker-clean` runs, and the volume is older than every grace period
- **THEN** the volume remains

#### Scenario: The owner drops it

- **WHEN** the owner runs `docker volume rm wrq-tools` while a container mounts it
- **THEN** Docker refuses and the job is unharmed; with no container mounting it the volume goes and the next job creates it empty

### Requirement: A job container gets the volume from the one definition

A Forgejo one-job's task containers and a `wrq run` job that declares `tools = true` SHALL mount the volume with the name, path and cap of the one definition and no other source: the generated runner config puts them in `container.options` and adds the tools volume to `valid_volumes` alongside the CA and configured entries; the compose override adds them to every started service of the job. A project's compose file and job file SHALL NOT name the volume or its path.

#### Scenario: A Forgejo task

- **WHEN** wrq generates the one-job config for a task
- **THEN** `container.options` carries `-v wrq-tools:/opt/wrq/tools` and `WRQ_TOOLS_MAX_BYTES`, and `valid_volumes` includes the tools volume alongside the CA and configured entries

#### Scenario: A `wrq run` job

- **WHEN** a container job declares `tools = true`
- **THEN** each of its started services, sidecars included, mounts the volume at the same path with the same cap

#### Scenario: The two cannot differ

- **WHEN** the one definition's name, path or cap changes
- **THEN** the one-job config and the compose override both render the new value, and a test that compares the two fails if either keeps a literal of its own

### Requirement: One install script, owned by wrq

The generic job image SHALL ship `wrq-tools-install`, and a project SHALL install its tools by calling it from the directory of its `mise.toml` and `mise.lock`. The script SHALL validate the selected tools namespace for mise's data, cache and state and keep the shared download locations under `/opt/wrq/tools`. It SHALL fail naming a variable that the project's configuration or the job's environment moved. It SHALL hold one `flock` on a file of the volume, for all projects, while verifying completion records and for the whole install, including when every tool is already installed. Projects SHALL NOT declare download extensions. A version counts as installed only when mise finds it complete. Allowlisted downloads SHALL have records written atomically only after verification of their locked artefact's identity; a missing record SHALL cause a locked check and a failed verification SHALL cause removal of the partial download and tool install followed by a locked reinstall and verification. After installation each locked tool outside the allowlist SHALL emit one warning naming the tool that any postinstall download is not covered by a record; the tool is covered only by mise's answer. An install cancelled halfway SHALL be redone by the next job.

#### Scenario: Two cold jobs at once

- **WHEN** two jobs call the script together on an empty volume
- **THEN** one installs while the other waits, both pass, and a third job on the warm volume verifies its records under the lock and installs nothing

#### Scenario: An install is cancelled

- **WHEN** a job is killed in the middle of an install
- **THEN** the next job installs the interrupted version again and its tools run

#### Scenario: A locked Rust toolchain is partial

- **WHEN** a locked Rust version is present but a required component cannot run or a locked target fails to compile, even with a completion record
- **THEN** the script names the version and failing requirement and exits 70 without removing the toolchain
- **AND** a missing Rust alias is restored if its recorded target runs cargo; otherwise the script names the alias, target and reason

#### Scenario: A download is aimed elsewhere

- **WHEN** a project's `mise.toml` sets `PLAYWRIGHT_BROWSERS_PATH` to a path outside the volume
- **THEN** the script fails naming the variable and installs nothing

### Requirement: The volume has a cap

The host config's `[tools] max_size` (default 40 GiB) SHALL be the most the volume may hold when a job installs a missing tool or downloads a missing artifact: the script SHALL refuse, naming the size, the cap and the command that drops the volume. A run that installs nothing SHALL NOT be refused for size. The volume's growth SHALL show only in the Hosts page's disk figure of the filesystem that holds it, and the host's disk floor SHALL treat it as used space and neither prune it nor stop a running job.

#### Scenario: A volume over its cap

- **WHEN** the volume holds more than `max_size` and a job has a tool or allowlisted download missing
- **THEN** the install is refused with that line, and a job whose tools and applicable allowlisted downloads are complete runs

#### Scenario: The disk falls below the floor

- **WHEN** the volume's growth brings the host below its disk floor
- **THEN** the ledger admits no new job on the host, running jobs go on, and the volume is untouched
