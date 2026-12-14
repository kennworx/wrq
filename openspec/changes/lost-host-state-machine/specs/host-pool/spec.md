## ADDED Requirements

### Requirement: Host contact states

The pool SHALL track whether each host's runner answers: up, then silent once `silent_after`
has passed since its last answer, then down once it has stayed silent for `down_after`. An
answer SHALL make the host up again. A silent or down host SHALL NOT be offered new jobs.
The same inputs and times SHALL give the same state whatever the tick frequency.

#### Scenario: Silence then down

- **WHEN** a runner answers at time 0 and nothing is heard afterwards
- **THEN** the host is silent at `silent_after` and down `down_after` after that

#### Scenario: A host returns

- **WHEN** a silent or down host answers
- **THEN** it is up and may be given jobs again

### Requirement: Queued jobs around a lost host

A queued job SHALL be placed only on an eligible host that answers, so a job whose first choice
went down goes to another eligible host. A job with no such host SHALL stay queued with a
reason naming the hosts that do not answer. A TLA job pinned to a host SHALL wait for that
host and SHALL NOT be placed elsewhere.

#### Scenario: Another host takes the job

- **WHEN** a queued container job's least-loaded host goes down and another eligible host answers
- **THEN** the job is placed on the other host

#### Scenario: No other eligible host

- **WHEN** the only eligible host is down
- **THEN** the job stays queued with a reason that names the host and its state

#### Scenario: Pinned TLA run

- **WHEN** a TLA job pinned to host `a` is queued and `a` is down while another host is idle
- **THEN** the job waits for `a` and is admitted on `a` once it answers

### Requirement: Lost contact

A running job on a host that went silent SHALL be kept as lost contact, with its containers left
alone. The first tick while the host is silent or down at or after `lost_grace`, counted from
when the host was marked silent, SHALL end the job `error: host lost` with a hint to resubmit.
If the coordinator processes a runner answer first, the job SHALL be settled from what its
containers and files show, including when both events have the same timestamp. wrq
SHALL NOT re-run a job by itself, including one that ended `host lost`.

#### Scenario: Grace passes

- **WHEN** a tick at or after the grace deadline finds the host silent or down
- **THEN** the job ends `error: host lost` with a line telling the agent to resubmit

#### Scenario: Host returns before expiry

- **WHEN** the coordinator processes the host's answer before the expiry tick
- **THEN** the job is settled from its containers and files and is not killed

#### Scenario: Host returns after expiry

- **WHEN** the host answers after a job ended `host lost`
- **THEN** the job stays ended and is not started again
