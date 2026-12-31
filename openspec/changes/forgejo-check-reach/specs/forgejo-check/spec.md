## ADDED Requirements

### Requirement: Check that the instance answers on the one-job's network

When the host config's `[forgejo]` table names a `network`, `wrq forgejo check` SHALL say, without starting a container, whether a running container on that network has the host of the registration's address (the one a one-job dials, which need not be the `api_url`'s) as its name or alias (`reachable`), or that the network is missing (Docker's own error), or that no container answers to it (`no such host`). Without a `network` it SHALL say nothing of reach and ask Docker nothing. It SHALL exit 0 only when every check it made passed.

#### Scenario: A container answers to the host

- **WHEN** the network exists and a running container on it has the instance's host as an alias
- **THEN** the output has a `reach:` line naming the host, the network and the container, ending `reachable`

#### Scenario: The registration's host differs from the API host

- **WHEN** the registration's address names `git.example.test`, `api_url` names another host, and only the other host is an alias on the network
- **THEN** the `reach:` line names `git.example.test` and says `no such host`

#### Scenario: Nobody answers to the host

- **WHEN** the network exists and no running container on it is named or aliased as the host
- **THEN** the output says `no such host` for it and the exit code is 1

#### Scenario: The network is missing

- **WHEN** Docker does not know the network
- **THEN** the output shows Docker's error and the exit code is 1
