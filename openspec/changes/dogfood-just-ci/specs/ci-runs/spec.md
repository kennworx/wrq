## ADDED Requirements

### Requirement: just ci runs its recipe as a wrq job when a coordinator answers
`just ci gate`, `just ci test <filterset>` and `just ci clippy` SHALL run `wrq run <recipe>` (with the
filterset after `--`) when `WRQ_CI_VIA` is `wrq`, or is `auto` (the default) and the wrq client runs and a
coordinator answers within `WRQ_CI_PROBE_SECS`; otherwise, and always when it is `script`, they SHALL run
the interim script with its CI slots. `wrq` SHALL never fall back to the script. The client SHALL be
`WRQ_BIN`, else `tmp/wrq`, else `wrq` on `PATH`. Either way the whole output SHALL be in
`tmp/ci-<recipe>.log`, the terminal SHALL show the same step report with the `wrq:` lines only in the log,
and the exit code SHALL be the recipe's. An interrupt SHALL cancel the wrq job (exit 130).

#### Scenario: the coordinator answers
- **WHEN** `WRQ_CI_VIA` is unset and the coordinator answers
- **THEN** `wrq run test -- 'test(x)'` runs the job and the script does not

#### Scenario: the coordinator is down or silent
- **WHEN** `WRQ_CI_VIA` is `auto` and the coordinator refuses or does not answer within the bound, or there is no wrq client
- **THEN** the script runs and the log says why

#### Scenario: forced wrq
- **WHEN** `WRQ_CI_VIA` is `wrq` and the coordinator is down or there is no client
- **THEN** the run fails with wrq's own exit code or an error, and the script does not run
