## ADDED Requirements

### Requirement: just ci builds the wrq client when none is found
`just ci gate`, `test` and `clippy` SHALL build the client from the checkout with `cargo build --release -p wrq-cli`
and install it as `tmp/wrq` when `WRQ_CI_VIA` is `auto` or `wrq` and there is no `WRQ_BIN`, no `tmp/wrq` and no `wrq` on `PATH`;
a later run SHALL use that file without building. Without `cargo`, or when the build fails,
`auto` SHALL run the script and say why in the log, and `wrq` SHALL fail. `script` SHALL never build.

#### Scenario: first use
- **WHEN** no client is found and `cargo` is on `PATH`
- **THEN** the client is built into `tmp/wrq` and the recipe runs as a wrq job

#### Scenario: the client exists
- **WHEN** `tmp/wrq` exists
- **THEN** it is used and nothing is built

#### Scenario: the build is not possible
- **WHEN** `cargo` is missing or the build fails and `WRQ_CI_VIA` is `auto`
- **THEN** the script runs and the log says why

### Requirement: a run through wrq takes no CI slot
A `just ci` run that goes through wrq SHALL NOT acquire a CI slot (`WRQ_CI_SLOTS`): wrq's ledger and the runner's host config
admit it, and a job that does not fit waits in wrq's queue. The CI slots SHALL apply to the script only.

#### Scenario: two gates at once
- **WHEN** two `just ci gate` runs start together
- **THEN** both are admitted and run when the host config has room for both; with room for one, the second waits in the queue
