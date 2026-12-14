## ADDED Requirements

### Requirement: just ci prefers the installed wrq client
`just ci gate`, `test` and `clippy` SHALL take the wrq client from `WRQ_BIN`, else `wrq` on `PATH`, else `tmp/wrq`, and SHALL build one only when none exists.

#### Scenario: an installed client and a built one
- **WHEN** `wrq` is on `PATH` and `tmp/wrq` exists
- **THEN** the job runs with the client on `PATH`

### Requirement: a client of another protocol is told to self-update
When the coordinator answers with a protocol mismatch, `just ci` SHALL stop with exit 64 and name `wrq self-update`; with `WRQ_CI_SELF_UPDATE=1` it SHALL run `wrq self-update` with the client, say so in the log and probe once more, and SHALL NOT build a client. A failed update SHALL leave the refusal.

#### Scenario: self-update by the gate
- **WHEN** the client's protocol is not the runner's and `WRQ_CI_SELF_UPDATE=1`
- **THEN** the log says `protocol mismatch: running wrq self-update` and the job runs with the updated client

### Requirement: a deploy says how clients are brought up to date
`just runner-deploy` SHALL end, once the runner runs the new version, by printing the `wrq self-update` command for the hosts that carry a client.

#### Scenario: a finished deploy
- **WHEN** the runner answers as the deployed version
- **THEN** the output ends with `run: wrq self-update`
